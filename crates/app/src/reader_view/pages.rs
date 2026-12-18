// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Getting pages on screen: bytes come from the book's [`PageSource`] on a
//! background thread, and pixels from the shared image cache.

use std::sync::Arc;

use gpui::RenderImage;
use reader::ReaderError;

use crate::images::decode::DecodeError;

/// Why a page cannot be shown. The reader shows it in place of the page,
/// and the other pages stay readable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageError {
    /// The book has no page at that index.
    Missing,
    /// The page is larger than the reader's limits allow.
    TooLarge,
    /// The page's format or compression is not supported.
    Unsupported,
    /// The page's data is damaged.
    Damaged,
    /// The file could not be read.
    Unreadable,
}

impl From<&ReaderError> for PageError {
    fn from(err: &ReaderError) -> Self {
        match err {
            ReaderError::Io(_) | ReaderError::Symlink { .. } => Self::Unreadable,
            ReaderError::PageOutOfRange { .. } | ReaderError::NoPages => Self::Missing,
            ReaderError::TooManyEntries { .. }
            | ReaderError::DirectoryTooLarge { .. }
            | ReaderError::TotalSizeTooLarge { .. }
            | ReaderError::EntryTooLarge { .. }
            | ReaderError::CompressionRatio { .. } => Self::TooLarge,
            ReaderError::UnsupportedCompression { .. }
            | ReaderError::Encrypted { .. }
            | ReaderError::UnsupportedEpub(_)
            | ReaderError::ReflowableEpub => Self::Unsupported,
            _ => Self::Damaged,
        }
    }
}

impl From<&DecodeError> for PageError {
    fn from(err: &DecodeError) -> Self {
        match err {
            DecodeError::UnknownFormat => Self::Unsupported,
            DecodeError::TooLarge => Self::TooLarge,
            DecodeError::Invalid(_) => Self::Damaged,
        }
    }
}

/// What the reader has for one page.
#[derive(Clone, Debug)]
pub enum PageState {
    /// Being read or decoded.
    Loading,
    /// Ready to draw.
    Ready(Arc<RenderImage>),
    /// It cannot be shown.
    Failed(PageError),
}

impl PageState {
    /// Whether the page is drawn.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    /// The error, if the page failed.
    #[must_use]
    pub fn error(&self) -> Option<PageError> {
        match self {
            Self::Failed(err) => Some(*err),
            _ => None,
        }
    }
}

/// The encoded bytes of one page, as far as the reader got them.
pub(super) enum Slot {
    /// Being read from the book; the task holds the read.
    Reading(#[allow(dead_code)] gpui::Task<()>),
    /// Read; the image cache decodes from these.
    Bytes(Arc<[u8]>),
    /// The read failed.
    Failed(PageError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_errors_map_to_what_the_user_can_act_on() {
        let io = ReaderError::Io(std::io::Error::other("gone"));
        assert_eq!(PageError::from(&io), PageError::Unreadable);
        let range = ReaderError::PageOutOfRange { index: 9, count: 3 };
        assert_eq!(PageError::from(&range), PageError::Missing);
        let bomb = ReaderError::CompressionRatio {
            name: "a.png".into(),
            limit: 100,
        };
        assert_eq!(PageError::from(&bomb), PageError::TooLarge);
        let broken = ReaderError::MalformedArchive("x".into());
        assert_eq!(PageError::from(&broken), PageError::Damaged);
        assert_eq!(
            PageError::from(&DecodeError::UnknownFormat),
            PageError::Unsupported
        );
        assert_eq!(
            PageError::from(&DecodeError::Invalid("x".into())),
            PageError::Damaged
        );
        assert_eq!(PageError::from(&DecodeError::TooLarge), PageError::TooLarge);
    }
}
