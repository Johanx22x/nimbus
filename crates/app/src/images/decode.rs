// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Decoding with caps checked before any pixel buffer is allocated
//! (security baseline, "Images": decoder bombs).

use std::{fmt, io::Cursor};

use gpui::RenderImage;
use image::{Frame, ImageReader, Limits};

/// Caps applied to every image before it is decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Widest image accepted, in pixels.
    pub max_width: u32,
    /// Tallest image accepted. Long-strip pages are tall, so this is high.
    pub max_height: u32,
    /// Most memory the decoder may allocate, in bytes.
    pub max_alloc: u64,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_width: 16_384,
            max_height: 65_535,
            max_alloc: 512 * 1024 * 1024,
        }
    }
}

/// Why an image did not decode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Not a format the app reads (PNG, JPEG, WebP).
    UnknownFormat,
    /// Larger than [`DecodeLimits`] allow.
    TooLarge,
    /// The data is damaged or the file could not be read.
    Invalid(String),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFormat => f.write_str("unsupported image format"),
            Self::TooLarge => f.write_str("image too large"),
            Self::Invalid(why) => write!(f, "invalid image: {why}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Decodes `bytes` into GPUI's BGRA format, applying EXIF orientation.
///
/// # Errors
///
/// Fails on unknown formats, damaged data, or images over the limits.
pub fn decode(bytes: &[u8], limits: DecodeLimits) -> Result<RenderImage, DecodeError> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| DecodeError::Invalid(e.to_string()))?;
    if reader.format().is_none() {
        return Err(DecodeError::UnknownFormat);
    }
    let mut caps = Limits::default();
    caps.max_image_width = Some(limits.max_width);
    caps.max_image_height = Some(limits.max_height);
    caps.max_alloc = Some(limits.max_alloc);
    reader.limits(caps);

    let mut decoder = reader.into_decoder().map_err(map_error)?;
    // Checked here as well: not every codec enforces `Limits` itself (the
    // PNG decoder in image 0.25 ignores `max_alloc`).
    let (width, height) = image::ImageDecoder::dimensions(&decoder);
    if width > limits.max_width || height > limits.max_height {
        return Err(DecodeError::TooLarge);
    }
    let rgba = u64::from(width) * u64::from(height) * 4;
    let needed = image::ImageDecoder::total_bytes(&decoder).saturating_add(rgba);
    if needed > limits.max_alloc {
        return Err(DecodeError::TooLarge);
    }
    let orientation = image::ImageDecoder::orientation(&mut decoder).map_err(map_error)?;
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(map_error)?;
    image.apply_orientation(orientation);
    let mut pixels = image.into_rgba8();
    // GPUI's sprite atlas takes BGRA.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(RenderImage::new(vec![Frame::new(pixels)]))
}

fn map_error(err: image::ImageError) -> DecodeError {
    match err {
        image::ImageError::Limits(_) => DecodeError::TooLarge,
        image::ImageError::Unsupported(_) => DecodeError::UnknownFormat,
        other => DecodeError::Invalid(other.to_string()),
    }
}

/// Bytes a decoded image occupies, all frames together.
#[must_use]
pub fn weight(image: &RenderImage) -> usize {
    (0..image.frame_count())
        .filter_map(|i| image.as_bytes(i).map(<[u8]>::len))
        .sum()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A generated PNG: our own test media, no third-party content.
    pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([x.to_le_bytes()[0], y.to_le_bytes()[0], 0x40, 0xff])
        });
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn decodes_to_bgra_with_the_right_size() {
        let image = decode(&png(3, 2), DecodeLimits::default()).unwrap();
        assert_eq!(weight(&image), 3 * 2 * 4);
        let size = image.size(0);
        assert_eq!((size.width.0, size.height.0), (3, 2));
        // Pixel (1, 0) is R=1, G=0, B=0x40 in RGBA: B, G, R, A in BGRA.
        assert_eq!(&image.as_bytes(0).unwrap()[4..8], &[0x40, 0, 1, 0xff]);
    }

    #[test]
    fn images_over_the_limits_are_refused_before_decoding() {
        let limits = DecodeLimits {
            max_width: 100,
            max_height: 100,
            ..DecodeLimits::default()
        };
        assert_eq!(
            decode(&png(101, 10), limits).err(),
            Some(DecodeError::TooLarge)
        );
        let tight = DecodeLimits {
            max_alloc: 1024,
            ..DecodeLimits::default()
        };
        assert_eq!(
            decode(&png(64, 64), tight).err(),
            Some(DecodeError::TooLarge)
        );
    }

    #[test]
    fn garbage_is_refused() {
        assert_eq!(
            decode(b"not an image at all", DecodeLimits::default()).err(),
            Some(DecodeError::UnknownFormat)
        );
        let mut truncated = png(8, 8);
        truncated.truncate(40);
        assert!(matches!(
            decode(&truncated, DecodeLimits::default()),
            Err(DecodeError::Invalid(_))
        ));
    }
}
