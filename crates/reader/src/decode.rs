// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Image decoding to RGBA, under limits, with downscaling.

use std::io::Cursor;

use fast_image_resize as resize;
use image::{DynamicImage, ImageDecoder, ImageReader};

use crate::{DecodeError, ImageLimits};

/// The box a decoded page must fit in. Pages are scaled down to fit,
/// keeping their aspect ratio, and never scaled up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TargetSize {
    /// Widest the result may be, in pixels.
    pub max_width: u32,
    /// Tallest the result may be, in pixels.
    pub max_height: u32,
}

impl TargetSize {
    /// The size a `width`×`height` image takes once fitted, at least 1×1.
    #[must_use]
    pub fn fit(self, width: u32, height: u32) -> (u32, u32) {
        if width <= self.max_width && height <= self.max_height {
            return (width, height);
        }
        let scale = f64::min(
            f64::from(self.max_width) / f64::from(width),
            f64::from(self.max_height) / f64::from(height),
        );
        // The products are below the original u32 sides, so they fit.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let scaled = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
        (scaled(width), scaled(height))
    }
}

/// A decoded page: 8-bit RGBA, row-major, no padding.
#[derive(Clone, PartialEq, Eq)]
pub struct DecodedPage {
    /// Width of `rgba`, in pixels.
    pub width: u32,
    /// Height of `rgba`, in pixels.
    pub height: u32,
    /// Width of the image as stored, before scaling.
    pub source_width: u32,
    /// Height of the image as stored, before scaling.
    pub source_height: u32,
    /// The pixels, `width × height × 4` bytes.
    pub rgba: Vec<u8>,
}

impl DecodedPage {
    /// Bytes this page holds in memory, the unit of the cache budget.
    #[must_use]
    pub fn byte_size(&self) -> usize {
        self.rgba.len()
    }
}

impl std::fmt::Debug for DecodedPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedPage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("source_width", &self.source_width)
            .field("source_height", &self.source_height)
            .finish_non_exhaustive()
    }
}

/// Decodes JPEG, PNG, WebP or the first frame of a GIF into RGBA, scaled
/// down to fit `target` when one is given.
///
/// The format is taken from the bytes, not from a file name. The header is
/// checked against `limits` before any pixel is decoded.
///
/// # Errors
///
/// [`DecodeError::UnsupportedFormat`] for other formats (AVIF included);
/// [`DecodeError::TooManyPixels`] or [`DecodeError::LimitExceeded`] for a
/// decoder bomb; [`DecodeError::Malformed`] for a truncated or corrupt file.
pub fn decode(
    bytes: &[u8],
    target: Option<TargetSize>,
    limits: &ImageLimits,
) -> Result<DecodedPage, DecodeError> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| DecodeError::Malformed(e.to_string()))?;
    if reader.format().is_none() {
        return Err(DecodeError::UnsupportedFormat);
    }
    let mut decoder_limits = image::Limits::default();
    decoder_limits.max_image_width = Some(limits.max_side);
    decoder_limits.max_image_height = Some(limits.max_side);
    decoder_limits.max_alloc = Some(limits.max_alloc);
    reader.limits(decoder_limits);

    // Reading the decoder only parses the header and applies the limits.
    let decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(DecodeError::Empty);
    }
    if u64::from(width) * u64::from(height) > limits.max_pixels {
        return Err(DecodeError::TooManyPixels {
            width,
            height,
            limit: limits.max_pixels,
        });
    }

    let rgba = DynamicImage::from_decoder(decoder)?.into_rgba8().into_raw();
    let (out_width, out_height) = target.map_or((width, height), |t| t.fit(width, height));
    let rgba = if (out_width, out_height) == (width, height) {
        rgba
    } else {
        downscale(rgba, (width, height), (out_width, out_height))?
    };
    Ok(DecodedPage {
        width: out_width,
        height: out_height,
        source_width: width,
        source_height: height,
        rgba,
    })
}

/// Scales RGBA pixels down with a Catmull-Rom filter, which keeps
/// screentones and line art sharp without the moiré of plain sampling.
fn downscale(rgba: Vec<u8>, from: (u32, u32), to: (u32, u32)) -> Result<Vec<u8>, DecodeError> {
    let source = resize::images::Image::from_vec_u8(from.0, from.1, rgba, resize::PixelType::U8x4)
        .map_err(|e| DecodeError::Malformed(e.to_string()))?;
    let mut target = resize::images::Image::new(to.0, to.1, resize::PixelType::U8x4);
    let options = resize::ResizeOptions::new().resize_alg(resize::ResizeAlg::Convolution(
        resize::FilterType::CatmullRom,
    ));
    resize::Resizer::new()
        .resize(&source, &mut target, &options)
        .map_err(|e| DecodeError::Malformed(e.to_string()))?;
    Ok(target.into_vec())
}

#[cfg(test)]
mod tests {
    use super::TargetSize;
    use proptest::prelude::*;

    #[test]
    fn fit_scales_down_only() {
        let box_ = TargetSize {
            max_width: 1000,
            max_height: 1000,
        };
        assert_eq!(box_.fit(500, 700), (500, 700));
        assert_eq!(box_.fit(2000, 3000), (667, 1000));
        assert_eq!(box_.fit(100_000, 1), (1000, 1));
    }

    proptest! {
        #[test]
        fn fit_stays_inside_the_box(
            w in 1u32..100_000, h in 1u32..100_000,
            bw in 1u32..10_000, bh in 1u32..10_000,
        ) {
            let (fw, fh) = TargetSize { max_width: bw, max_height: bh }.fit(w, h);
            prop_assert!(fw >= 1 && fh >= 1);
            prop_assert!(fw <= w.max(1) && fh <= h.max(1));
            prop_assert!(fw <= bw.max(1) && fh <= bh.max(1));
        }
    }
}
