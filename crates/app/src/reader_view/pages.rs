// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Getting pages on screen: bytes come from the book's [`PageSource`] on a
//! background thread, and pixels from the shared image cache.

use std::sync::Arc;

use gpui::RenderImage;
use reader::ReaderError;

use super::Extent;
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
            | ReaderError::CompressionRatio { .. }
            | ReaderError::FileTooLarge { .. }
            | ReaderError::TooManyPages { .. }
            | ReaderError::DecompressionBomb { .. }
            | ReaderError::RenderTimeout { .. } => Self::TooLarge,
            ReaderError::UnsupportedCompression { .. }
            | ReaderError::Encrypted { .. }
            | ReaderError::UnsupportedEpub(_)
            | ReaderError::ReflowableEpub
            | ReaderError::Protected => Self::Unsupported,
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

/// The largest side the GPU's texture atlas takes, by default. GPUI does
/// not expose the device limit; 16,384 px is what desktop GPUs give
/// (`max_texture_dimension_2d`). Taller pages are cut into tiles below it,
/// wider ones are refused with [`PageError::TooLarge`].
pub const TEXTURE_LIMIT: u32 = 16_384;

/// A decoded page: one image, or tiles of it from top to bottom when it is
/// taller than the texture limit.
#[derive(Clone, Debug)]
pub struct PageImage {
    /// The tiles, top first; one for most pages.
    pub tiles: Vec<Arc<RenderImage>>,
    /// The whole page's size in pixels.
    pub size: Extent,
}

/// What the reader has for one page.
#[derive(Clone, Debug)]
pub enum PageState {
    /// Being read or decoded.
    Loading,
    /// Ready to draw.
    Ready(PageImage),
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

/// A page taller than the texture limit, being cut or cut.
pub(super) enum Tiles {
    /// Being cut on a background thread.
    Cutting(#[allow(dead_code)] gpui::Task<()>),
    /// Cut.
    Ready(PageImage),
}

/// The size of a decoded image.
#[must_use]
pub fn size_of(image: &RenderImage) -> Extent {
    let size = image.size(0);
    #[allow(clippy::cast_precision_loss)]
    Extent::new(size.width.0 as f32, size.height.0 as f32)
}

/// Where tiles `heights` pixels tall start and end once scaled by `scale`,
/// from 0 to the page's bottom: each edge on a whole device pixel
/// (`device` per logical pixel), and each tile starting where the one
/// above ends.
#[must_use]
pub fn tile_edges(heights: &[f32], scale: f32, device: f32) -> Vec<f32> {
    let device = if device > 0.0 { device } else { 1.0 };
    let mut edges = Vec::with_capacity(heights.len() + 1);
    let mut y = 0.0;
    edges.push(0.0);
    for h in heights {
        y += h;
        edges.push((y * scale * device).round() / device);
    }
    edges
}

/// Cuts `image` into tiles at most `limit` pixels tall, top first. The
/// pixels are copied as they are: the atlas format stays.
#[must_use]
pub fn cut(image: &RenderImage, limit: u32) -> Vec<RenderImage> {
    let size = image.size(0);
    let width = u32::try_from(size.width.0).unwrap_or(0);
    let height = u32::try_from(size.height.0).unwrap_or(0);
    let Some(bytes) = image.as_bytes(0) else {
        return Vec::new();
    };
    let row = width as usize * 4;
    let limit = limit.max(1);
    (0..height)
        .step_by(limit as usize)
        .filter_map(|top| {
            let rows = limit.min(height - top);
            let start = top as usize * row;
            let end = start + rows as usize * row;
            let pixels = image::RgbaImage::from_raw(width, rows, bytes.get(start..end)?.to_vec())?;
            Some(RenderImage::new(vec![image::Frame::new(pixels)]))
        })
        .collect()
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
        let pdf_bomb = ReaderError::DecompressionBomb { limit: 1 };
        assert_eq!(PageError::from(&pdf_bomb), PageError::TooLarge);
        let slow = ReaderError::RenderTimeout {
            index: 0,
            limit_ms: 1,
        };
        assert_eq!(PageError::from(&slow), PageError::TooLarge);
        assert_eq!(
            PageError::from(&ReaderError::Protected),
            PageError::Unsupported
        );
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

    #[test]
    fn tall_images_are_cut_into_tiles_under_the_limit() {
        let rows = image::RgbaImage::from_fn(3, 10, |x, y| {
            image::Rgba([u8::try_from(y).unwrap(), u8::try_from(x).unwrap(), 0, 255])
        });
        let image = RenderImage::new(vec![image::Frame::new(rows)]);
        let tiles = cut(&image, 4);
        let heights: Vec<_> = tiles.iter().map(|t| t.size(0).height.0).collect();
        assert_eq!(heights, [4, 4, 2]);
        // Row 9 is the second row of the last tile; pixel (1, 9).
        let last = tiles[2].as_bytes(0).unwrap();
        assert_eq!(&last[3 * 4 + 4..3 * 4 + 8], &[9, 1, 0, 255]);
        assert_eq!(cut(&image, 10).len(), 1);
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn tile_edges_fall_on_whole_device_pixels() {
        // 3 tiles of 333 px scaled by 0.37 at 1.5 device pixels per pixel.
        let edges = tile_edges(&[333.0, 333.0, 334.0], 0.37, 1.5);
        assert_eq!(edges.len(), 4);
        assert_eq!(edges[0], 0.0);
        for edge in &edges {
            let device = edge * 1.5;
            assert!((device - device.round()).abs() < 1e-3, "{edge}");
        }
        assert!(edges.windows(2).all(|w| w[0] < w[1]));
        assert!((edges[3] - 370.0).abs() < 1.0);
    }
}
