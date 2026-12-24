// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A fictional test book, generated at run time: plain shapes on plain
//! colours, never anyone's artwork. The reader's unit tests and the
//! `reader-view` example both use it.

use std::{io::Cursor, path::Path};

use image::{ImageFormat, Rgba, RgbaImage};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// Bytes that are not an image, for a page that fails to decode.
pub const BROKEN_PAGE: &[u8] = b"this page is not an image";

/// Page `index` of a generated book: a paper page with a grid of panels
/// whose layout changes from page to page, and as many ticks along the
/// bottom margin as the page number, so pages are told apart at a glance.
#[must_use]
pub fn page_png(index: usize, width: u32, height: u32) -> Vec<u8> {
    const PAPER: Rgba<u8> = Rgba([0xf4, 0xf1, 0xea, 0xff]);
    const INK: Rgba<u8> = Rgba([0x1a, 0x1d, 0x21, 0xff]);
    const ACCENT: Rgba<u8> = Rgba([0xf2, 0xa5, 0x41, 0xff]);
    let seed = u32::try_from(index).unwrap_or(0);
    let margin = (width / 14).max(2);
    let gutter = (width / 48).max(1);
    let line = (width / 240).max(1);
    let tick = (width / 60).max(1);
    // Saturating: a short, wide page may have less height than margins.
    let split = margin + height.saturating_sub(2 * margin) * (3 + seed % 4) / 9;
    let column = margin + width.saturating_sub(2 * margin) * (2 + seed % 3) / 6;
    let image = RgbaImage::from_fn(width, height, |x, y| {
        let inside = x >= margin && x + margin < width && y >= margin && y + margin < height;
        if !inside {
            let ticks_row = y + margin / 2 >= height && y + margin / 4 < height;
            let n = x.saturating_sub(margin) / (tick * 2);
            if ticks_row && x >= margin && (x - margin) % (tick * 2) < tick && n <= seed {
                return ACCENT;
            }
            return PAPER;
        }
        let in_gutter = y.abs_diff(split) < gutter || (y > split && x.abs_diff(column) < gutter);
        if in_gutter {
            return PAPER;
        }
        // Panel outlines: within `line` of a margin or gutter edge.
        let near_edge = x < margin + line
            || x + margin + line >= width
            || y < margin + line
            || y + margin + line >= height
            || y.abs_diff(split) < gutter + line
            || (y > split && x.abs_diff(column) < gutter + line);
        if near_edge {
            return INK;
        }
        let shade = u8::try_from(y * 48 / height.max(1)).unwrap_or(0);
        let hue = u8::try_from((seed * 29) % 48).unwrap_or(0);
        Rgba([
            0xd8u8.saturating_sub(shade),
            0xcfu8.saturating_sub(shade).saturating_sub(hue / 2),
            0xc0u8.saturating_sub(shade).saturating_sub(hue),
            0xff,
        ])
    });
    let mut out = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .expect("encoding an in-memory image cannot fail");
    out
}

/// Writes a CBZ of `pages` generated pages at `width`×`height` to `path`.
/// Page `broken`, if any, holds bytes that do not decode.
///
/// # Panics
///
/// If the file cannot be written: this is test setup.
pub fn write_cbz(path: &Path, pages: usize, width: u32, height: u32, broken: Option<usize>) {
    let file = std::fs::File::create(path).expect("create the test CBZ");
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for index in 0..pages {
        zip.start_file(format!("{:03}.png", index + 1), options)
            .expect("start a page");
        let bytes = if broken == Some(index) {
            BROKEN_PAGE.to_vec()
        } else {
            page_png(index, width, height)
        };
        std::io::Write::write_all(&mut zip, &bytes).expect("write a page");
    }
    zip.finish().expect("finish the test CBZ");
}
