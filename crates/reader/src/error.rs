// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Typed errors. Every limit has its own variant, so the app can tell a
//! hostile or broken file from an I/O failure.

use std::io;

/// An error while opening a book or reading or decoding one of its pages.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ReaderError {
    /// The operating system failed to read the file or folder.
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    /// The file is not a ZIP archive, or its structure is broken.
    #[error("malformed archive: {0}")]
    MalformedArchive(String),

    /// The file is a well-formed EPUB that this reader cannot show.
    #[error("unsupported EPUB: {0}")]
    UnsupportedEpub(String),

    /// The EPUB has text pages only. Reflowable text needs a layout engine,
    /// which the manga reader does not have.
    #[error("the EPUB is reflowable text with no page images")]
    ReflowableEpub,

    /// The archive, folder or EPUB has no readable pages.
    #[error("no pages found")]
    NoPages,

    /// The requested page index is past the last page.
    #[error("page {index} is out of range ({count} pages)")]
    PageOutOfRange {
        /// The requested index.
        index: usize,
        /// The number of pages in the book.
        count: usize,
    },

    /// The archive or folder has more entries than allowed.
    #[error("too many entries: {count} (limit {limit})")]
    TooManyEntries {
        /// Entries found, or a lower bound when listing stopped early.
        count: u64,
        /// The configured limit.
        limit: u64,
    },

    /// The archive's central directory is larger than allowed.
    #[error("central directory of {size} bytes exceeds the limit of {limit}")]
    DirectoryTooLarge {
        /// The declared directory size.
        size: u64,
        /// The configured limit.
        limit: u64,
    },

    /// The declared uncompressed sizes add up to more than allowed.
    #[error("total uncompressed size {total} bytes exceeds the limit of {limit}")]
    TotalSizeTooLarge {
        /// The declared total, or a lower bound when it overflowed.
        total: u64,
        /// The configured limit.
        limit: u64,
    },

    /// One entry or file is larger than allowed.
    #[error("entry {name:?} is {size} bytes (limit {limit})")]
    EntryTooLarge {
        /// The entry name.
        name: String,
        /// Its size, declared or measured.
        size: u64,
        /// The configured limit.
        limit: u64,
    },

    /// An entry expands far more than real images do: a zip bomb.
    #[error("entry {name:?} has a compression ratio above {limit}:1")]
    CompressionRatio {
        /// The entry name.
        name: String,
        /// The configured ratio limit.
        limit: u64,
    },

    /// An entry decompressed to a different size than its header declares.
    #[error("entry {name:?} does not match its declared size")]
    SizeMismatch {
        /// The entry name.
        name: String,
    },

    /// An entry name is absolute or climbs out of the archive root.
    #[error("unsafe path in archive: {name:?}")]
    PathTraversal {
        /// The entry name as stored.
        name: String,
    },

    /// A name is not valid UTF-8 (it is shown lossily here).
    #[error("name is not valid UTF-8: {name:?}")]
    NonUtf8Name {
        /// The name, decoded lossily for display only.
        name: String,
    },

    /// A folder entry is a symbolic link; links are never followed.
    #[error("symbolic link refused: {name:?}")]
    Symlink {
        /// The link's file name.
        name: String,
    },

    /// The entry is encrypted.
    #[error("entry {name:?} is encrypted")]
    Encrypted {
        /// The entry name.
        name: String,
    },

    /// The entry uses a compression method this build cannot read.
    #[error("entry {name:?} uses an unsupported compression method")]
    UnsupportedCompression {
        /// The entry name.
        name: String,
    },

    /// The PDF is encrypted: opening it would need a password.
    #[error("the PDF is password-protected")]
    Protected,

    /// The file is not a PDF the library can read, or its structure is
    /// broken past repair.
    #[error("malformed PDF: {0}")]
    MalformedPdf(String),

    /// The file is larger than the reader takes.
    #[error("file is {size} bytes (limit {limit})")]
    FileTooLarge {
        /// The file's size.
        size: u64,
        /// The configured limit.
        limit: u64,
    },

    /// The book has more pages than allowed.
    #[error("too many pages: {count} (limit {limit})")]
    TooManyPages {
        /// Pages found; for a PDF, one past the limit, where the page-tree
        /// walk stops.
        count: usize,
        /// The configured limit.
        limit: usize,
    },

    /// A compressed stream expands past the limits: a decompression bomb.
    #[error("a compressed stream expands past {limit} bytes")]
    DecompressionBomb {
        /// The limit that was hit, per stream or for the whole file.
        limit: u64,
    },

    /// Rendering a page took longer than allowed.
    #[error("page {index} took longer than {limit_ms} ms to render")]
    RenderTimeout {
        /// The page index.
        index: usize,
        /// The configured time limit.
        limit_ms: u64,
    },

    /// The page was no longer wanted before it was ready.
    #[error("page {index} is no longer wanted")]
    Cancelled {
        /// The page index.
        index: usize,
    },

    /// A page image could not be decoded.
    #[error("page {index}: {source}")]
    Decode {
        /// The page index.
        index: usize,
        /// Why decoding failed.
        source: DecodeError,
    },
}

/// An error while decoding one image.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DecodeError {
    /// The bytes are not in a format this build decodes (AVIF included).
    #[error("unsupported or unknown image format")]
    UnsupportedFormat,

    /// The image declares more pixels than allowed: a decoder bomb.
    #[error("image is {width}x{height}, over the limit of {limit} pixels")]
    TooManyPixels {
        /// Declared width.
        width: u32,
        /// Declared height.
        height: u32,
        /// The configured pixel limit.
        limit: u64,
    },

    /// The decoder hit a dimension or memory limit.
    #[error("image exceeds a decoder limit: {0}")]
    LimitExceeded(String),

    /// The image is truncated or corrupt.
    #[error("malformed image: {0}")]
    Malformed(String),

    /// The image has a zero width or height.
    #[error("image has no pixels")]
    Empty,
}

impl From<image::ImageError> for DecodeError {
    fn from(error: image::ImageError) -> Self {
        use image::ImageError;
        match error {
            ImageError::Unsupported(_) => Self::UnsupportedFormat,
            ImageError::Limits(limit) => Self::LimitExceeded(limit.to_string()),
            ImageError::Decoding(e) => Self::Malformed(e.to_string()),
            ImageError::Parameter(e) => Self::Malformed(e.to_string()),
            ImageError::IoError(e) => Self::Malformed(e.to_string()),
            ImageError::Encoding(e) => Self::Malformed(e.to_string()),
        }
    }
}

/// Maps a ZIP library error for entry `name` to a typed error.
pub(crate) fn from_zip(error: zip::result::ZipError, name: &str) -> ReaderError {
    use zip::result::ZipError;
    match error {
        ZipError::Io(e) => ReaderError::Io(e),
        ZipError::CompressionMethodNotSupported(_) => ReaderError::UnsupportedCompression {
            name: name.to_owned(),
        },
        ZipError::InvalidPassword => ReaderError::Encrypted {
            name: name.to_owned(),
        },
        ZipError::UnsupportedArchive(msg) if msg == ZipError::PASSWORD_REQUIRED => {
            ReaderError::Encrypted {
                name: name.to_owned(),
            }
        }
        other => ReaderError::MalformedArchive(other.to_string()),
    }
}
