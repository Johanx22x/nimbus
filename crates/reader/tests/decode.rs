// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Image decoding: formats, scaling, and decoder bombs.

mod common;

use std::time::{Duration, Instant};

use common::{encode, jpeg, pattern_rgb, png, png_header_only};
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use reader::{DecodeError, ImageLimits, TargetSize, decode};

fn limits() -> ImageLimits {
    ImageLimits::default()
}

#[test]
fn decodes_every_supported_format_to_rgba() {
    let rgba = DynamicImage::ImageRgba8(RgbaImage::from_pixel(3, 2, Rgba([10, 20, 30, 255])));
    let rgb = DynamicImage::ImageRgb8(pattern_rgb(3, 2));
    for (image, format) in [
        (rgba.clone(), ImageFormat::Png),
        (rgb, ImageFormat::Jpeg),
        (rgba.clone(), ImageFormat::WebP),
        (rgba, ImageFormat::Gif),
    ] {
        let page = decode(&encode(&image, format), None, &limits()).unwrap();
        assert_eq!((page.width, page.height), (3, 2), "{format:?}");
        assert_eq!(page.rgba.len(), 3 * 2 * 4, "{format:?}");
    }
}

#[test]
fn png_pixels_survive_exactly() {
    let page = decode(&png(2, 2), None, &limits()).unwrap();
    assert_eq!(page.rgba, [1, 2, 3, 255].repeat(4));
}

#[test]
fn gif_yields_its_first_frame() {
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame};
    let mut bytes = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut bytes);
        let red = RgbaImage::from_pixel(2, 2, Rgba([255, 0, 0, 255]));
        let blue = RgbaImage::from_pixel(2, 2, Rgba([0, 0, 255, 255]));
        for image in [red, blue] {
            encoder
                .encode_frame(Frame::from_parts(
                    image,
                    0,
                    0,
                    Delay::from_numer_denom_ms(10, 1),
                ))
                .unwrap();
        }
    }
    let page = decode(&bytes, None, &limits()).unwrap();
    assert_eq!(&page.rgba[..4], &[255, 0, 0, 255]);
}

#[test]
fn pages_are_scaled_down_to_the_target() {
    let target = TargetSize {
        max_width: 100,
        max_height: 100,
    };
    let page = decode(&png(400, 200), Some(target), &limits()).unwrap();
    assert_eq!((page.width, page.height), (100, 50));
    assert_eq!((page.source_width, page.source_height), (400, 200));
    assert_eq!(page.byte_size(), 100 * 50 * 4);

    let small = decode(&png(10, 20), Some(target), &limits()).unwrap();
    assert_eq!((small.width, small.height), (10, 20));
}

#[test]
fn a_50k_by_50k_png_header_is_refused_before_decoding() {
    // The bytes hold a header and no pixel data: a decoder that went past
    // the header would fail for the missing data, not for a limit. The
    // error says the header alone refused it; no clock is needed, and a
    // loaded machine cannot fail it.
    let bytes = png_header_only(50_000, 50_000);
    let err = decode(&bytes, None, &limits()).expect_err("bomb decoded");
    assert!(
        matches!(
            err,
            DecodeError::LimitExceeded(_) | DecodeError::TooManyPixels { .. }
        ),
        "{err:?}"
    );
}

#[test]
fn the_pixel_limit_applies_below_the_side_limit() {
    // 20000 × 20000 has both sides under 32768 but 400 Mpx in total.
    let err = decode(&png_header_only(20_000, 20_000), None, &limits()).expect_err("bomb decoded");
    assert!(
        matches!(
            err,
            DecodeError::TooManyPixels {
                width: 20_000,
                height: 20_000,
                ..
            }
        ),
        "{err:?}"
    );
}

#[test]
fn a_truncated_jpeg_does_not_panic() {
    let full = jpeg(64, 64);
    for cut in [2, 20, full.len() / 4, full.len() / 2, full.len() - 2] {
        // A JPEG cut mid-scan may still decode, padded, as browsers show
        // it; a cut inside the headers must be an error. Neither panics.
        let result = decode(&full[..cut], None, &limits());
        if cut <= 20 {
            assert!(result.is_err(), "cut at {cut} decoded");
        }
        if let Ok(page) = result {
            assert_eq!(page.rgba.len(), 64 * 64 * 4);
        }
    }
}

#[test]
fn unknown_bytes_are_an_unsupported_format() {
    assert!(matches!(
        decode(b"definitely not an image", None, &limits()),
        Err(DecodeError::UnsupportedFormat)
    ));
    // AVIF is not decoded by this build.
    let avif_header = b"\0\0\0\x1cftypavif\0\0\0\0avifmif1miaf";
    assert!(matches!(
        decode(avif_header, None, &limits()),
        Err(DecodeError::UnsupportedFormat)
    ));
}

mod fuzz {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Mutated images of every format never panic.
        #[test]
        fn mutated_images_never_panic(
            format in prop::sample::select(vec![
                ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP, ImageFormat::Gif,
            ]),
            flips in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..8),
        ) {
            let mut bytes = encode(&DynamicImage::ImageRgb8(pattern_rgb(16, 16)), format);
            for (index, value) in flips {
                let at = index.index(bytes.len());
                bytes[at] = value;
            }
            let small = ImageLimits { max_pixels: 1 << 20, max_side: 4096, max_alloc: 64 << 20 };
            let _ = decode(&bytes, Some(TargetSize { max_width: 8, max_height: 8 }), &small);
        }
    }
}

/// Decode time of a 2000×3000 JPEG. Run with
/// `cargo test --release -p reader --test decode -- --ignored --nocapture`.
#[test]
#[ignore = "measurement, not a check"]
fn measure_jpeg_2000x3000() {
    let bytes = jpeg(2000, 3000);
    let target = TargetSize {
        max_width: 1000,
        max_height: 1500,
    };
    for (label, target) in [("full size", None), ("to 1000x1500", Some(target))] {
        let mut times: Vec<Duration> = (0..9)
            .map(|_| {
                let started = Instant::now();
                let page = decode(&bytes, target, &limits()).unwrap();
                let elapsed = started.elapsed();
                assert_eq!(page.source_width, 2000);
                elapsed
            })
            .collect();
        times.sort();
        println!(
            "2000x3000 JPEG ({} KiB), {label}: median {:?}, min {:?}, max {:?}",
            bytes.len() / 1024,
            times[4],
            times[0],
            times[8]
        );
    }
}
