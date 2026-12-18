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
    /// Most pixels (width × height) accepted: a narrow strip may be tall
    /// and a wide spread wide, but not both at once.
    pub max_pixels: u64,
    /// Most memory the decoder may allocate, in bytes.
    pub max_alloc: u64,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_width: 16_384,
            max_height: 65_535,
            // As the reader's own limit: a two-page spread at print
            // resolution, 256 MiB as RGBA.
            max_pixels: 64 * 1024 * 1024,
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
    if width > limits.max_width
        || height > limits.max_height
        || u64::from(width) * u64::from(height) > limits.max_pixels
    {
        return Err(DecodeError::TooLarge);
    }
    let orientation = image::ImageDecoder::orientation(&mut decoder).map_err(map_error)?;
    let output = image::ImageDecoder::total_bytes(&decoder);
    if peak_bytes(output, width, height, orientation) > limits.max_alloc {
        return Err(DecodeError::TooLarge);
    }
    let mut image = image::DynamicImage::from_decoder(decoder).map_err(map_error)?;
    image.apply_orientation(orientation);
    Ok(from_rgba(image.into_rgba8()))
}

/// Hands decoded RGBA pixels to GPUI as they are, with no encoding in
/// between: the channels are swapped in place to the BGRA order of its
/// sprite atlas.
#[must_use]
pub fn from_rgba(mut pixels: image::RgbaImage) -> RenderImage {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    RenderImage::new(vec![Frame::new(pixels)])
}

/// An upper bound on the memory [`decode`] needs for an image whose
/// decoder output is `decoded` bytes: that buffer, a rotated copy when the
/// orientation turns the image a quarter (the rotation is not done in
/// place), and the 8-bit RGBA buffer the atlas gets. With 16 bits per
/// channel the decoder output is twice the RGBA size, and `decoded` says
/// so.
fn peak_bytes(
    decoded: u64,
    width: u32,
    height: u32,
    orientation: image::metadata::Orientation,
) -> u64 {
    use image::metadata::Orientation;
    let rotated = match orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => decoded,
        Orientation::NoTransforms
        | Orientation::Rotate180
        | Orientation::FlipHorizontal
        | Orientation::FlipVertical => 0,
    };
    let rgba = u64::from(width) * u64::from(height) * 4;
    decoded.saturating_add(rotated).saturating_add(rgba)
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
        let few = DecodeLimits {
            max_pixels: 99,
            ..DecodeLimits::default()
        };
        assert_eq!(
            decode(&png(10, 10), few).err(),
            Some(DecodeError::TooLarge),
            "within each side, over the pixel count"
        );
        assert!(decode(&png(9, 11), few).is_ok());
        let tight = DecodeLimits {
            max_alloc: 1024,
            ..DecodeLimits::default()
        };
        assert_eq!(
            decode(&png(64, 64), tight).err(),
            Some(DecodeError::TooLarge)
        );
    }

    /// A PNG whose EXIF data says to turn it a quarter clockwise.
    fn turned_png(width: u32, height: u32) -> Vec<u8> {
        use image::ImageEncoder as _;
        // Big-endian TIFF header, one IFD entry: Orientation (0x0112),
        // SHORT, count 1, value 6 (rotate 90 degrees clockwise).
        let exif = vec![
            b'M', b'M', 0, 42, 0, 0, 0, 8, // header, IFD at offset 8
            0, 1, // one entry
            0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0, // the entry
            0, 0, 0, 0, // no next IFD
        ];
        let img = image::RgbaImage::from_pixel(width, height, image::Rgba([9, 9, 9, 255]));
        let mut out = Vec::new();
        let mut encoder = image::codecs::png::PngEncoder::new(&mut out);
        encoder.set_exif_metadata(exif).unwrap();
        encoder
            .write_image(img.as_raw(), width, height, image::ExtendedColorType::Rgba8)
            .unwrap();
        out
    }

    #[test]
    fn a_quarter_turn_counts_its_extra_buffer() {
        // The EXIF orientation is honoured: 64×32 comes out 32×64.
        let image = decode(&turned_png(64, 32), DecodeLimits::default()).unwrap();
        let size = image.size(0);
        assert_eq!((size.width.0, size.height.0), (32, 64));

        // 64×64 RGBA: 16 KiB decoded plus 16 KiB for the atlas, and 16 KiB
        // more for the rotated copy.
        let limits = DecodeLimits {
            max_alloc: 40_000,
            ..DecodeLimits::default()
        };
        assert!(decode(&png(64, 64), limits).is_ok());
        assert_eq!(
            decode(&turned_png(64, 64), limits).err(),
            Some(DecodeError::TooLarge)
        );
    }

    #[test]
    fn sixteen_bit_images_count_their_wider_samples() {
        let img = image::ImageBuffer::<image::Rgba<u16>, _>::from_pixel(
            64,
            64,
            image::Rgba([1, 2, 3, u16::MAX]),
        );
        let mut bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        // 32 KiB decoded at 16 bits, plus 16 KiB at 8 bits.
        let fits = |max_alloc| DecodeLimits {
            max_alloc,
            ..DecodeLimits::default()
        };
        assert!(decode(&bytes, fits(48 * 1024)).is_ok());
        assert_eq!(
            decode(&bytes, fits(48 * 1024 - 1)).err(),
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
