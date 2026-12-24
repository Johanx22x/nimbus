// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Rendering a page with hayro, at a size chosen here.

use hayro::hayro_interpret::{InterpreterSettings, RenderContent};
use hayro::hayro_syntax::page::Page;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

use crate::{PdfLimits, TargetSize};

/// A rendered page: 8-bit RGB, row-major, opaque.
pub(crate) struct Rendered {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgb: Vec<u8>,
}

/// The pixel size a page of `points` (width, height) takes when fitted
/// into `target`, scaled up or down, within the render pixel limit and
/// the renderer's 65,535-pixel sides. At least 1×1.
pub(crate) fn pixel_size(points: (f32, f32), target: TargetSize, limits: &PdfLimits) -> (u32, u32) {
    let (w, h) = (f64::from(points.0.max(1.0)), f64::from(points.1.max(1.0)));
    let mut scale = f64::min(
        f64::from(target.max_width.max(1)) / w,
        f64::from(target.max_height.max(1)) / h,
    );
    // Precision loss is harmless: the limit is a few tens of millions.
    #[allow(clippy::cast_precision_loss)]
    let max_pixels = limits.max_render_pixels.max(1) as f64;
    if w * h * scale * scale > max_pixels {
        scale = (max_pixels / (w * h)).sqrt();
    }
    let side = |v: f64| {
        // Clamped to the renderer's sides first, so the cast is exact.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let px = (v * scale).floor().clamp(1.0, f64::from(u16::MAX)) as u32;
        px
    };
    (side(w), side(h))
}

/// Renders `page` to `size` pixels on white, without its annotations:
/// comments and form fields are not part of a manga page.
pub(crate) fn render(page: &Page<'_>, size: (u32, u32)) -> Rendered {
    let (w, h) = page.render_dimensions();
    // The sides are below 65,536, so they are exact as `f32`.
    #[allow(clippy::cast_precision_loss)]
    let (sw, sh) = (size.0 as f32, size.1 as f32);
    let settings = InterpreterSettings {
        render_content: RenderContent::PAGE,
        ..InterpreterSettings::default()
    };
    let pixmap = hayro::render(
        page,
        &RenderCache::new(),
        &settings,
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: sw / w.max(1.0),
            y_scale: sh / h.max(1.0),
            bg_color: WHITE,
        },
    );
    let (width, height) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
    // Drawn on opaque white, so premultiplied and straight alpha agree.
    let rgba = pixmap.data_as_u8_slice();
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    for px in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
    }
    Rendered { width, height, rgb }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_scale_up_or_down_into_the_box_and_the_pixel_limit() {
        let limits = PdfLimits::default();
        let box_ = TargetSize {
            max_width: 1600,
            max_height: 2400,
        };
        // A 5 × 7.5 inch page fills the box's height.
        assert_eq!(pixel_size((360.0, 540.0), box_, &limits), (1600, 2400));
        assert_eq!(pixel_size((3600.0, 5400.0), box_, &limits), (1600, 2400));
        // A wide spread fills the width.
        assert_eq!(pixel_size((720.0, 540.0), box_, &limits), (1600, 1200));
        let tight = PdfLimits {
            max_render_pixels: 10_000,
            ..limits
        };
        let (w, h) = pixel_size((360.0, 540.0), box_, &tight);
        assert!(u64::from(w) * u64::from(h) <= 10_000, "{w}x{h}");
        // Degenerate pages still give a pixel.
        assert_eq!(pixel_size((0.0, 0.0), box_, &tight).0.min(1), 1);
        let huge = TargetSize {
            max_width: u32::MAX,
            max_height: u32::MAX,
        };
        let (w, h) = pixel_size((1.0, 100_000.0), huge, &limits);
        assert!(w >= 1 && u16::try_from(h).is_ok());
    }
}
