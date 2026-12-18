// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Covers: the first page of a work's first chapter, scaled down off the
//! UI thread and kept in the image cache. A work with nothing on disk, or
//! a page that does not load, gets generated art: a gradient picked from
//! its title, with the title on it. Never anyone else's artwork.

use std::{io::Cursor, path::Path, sync::Arc};

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, ImageSource, IntoElement, ObjectFit,
    ParentElement, Rgba, Styled, StyledImage as _, div, img, linear_color_stop, linear_gradient,
    rgb,
};

use crate::{
    images::{ImageCache, ImageInput, ImageState, Loader},
    theme::Theme,
};

/// Largest side a cover is kept at, in pixels: sharp at twice the
/// detail page's size, and about 0.6 MB decoded.
pub const COVER_BOX: (u32, u32) = (420, 630);

/// Reads the first page of the book at `path` and shrinks it to
/// [`COVER_BOX`], as PNG bytes for the image cache.
fn first_page(path: &Path) -> Result<Vec<u8>, String> {
    let book = reader::open(path, reader::BookLimits::default()).map_err(|e| e.to_string())?;
    let bytes = book.read_page(0).map_err(|e| e.to_string())?;
    let target = reader::TargetSize {
        max_width: COVER_BOX.0,
        max_height: COVER_BOX.1,
    };
    let page = reader::decode(&bytes, Some(target), &reader::ImageLimits::default())
        .map_err(|e| e.to_string())?;
    let image = image::RgbaImage::from_raw(page.width, page.height, page.rgba)
        .ok_or("the page has the wrong size")?;
    let mut out = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Gradient pairs for generated covers, dark enough for white text.
const PALETTE: [(u32, u32); 8] = [
    (0x001d_3550, 0x005b_86a8),
    (0x007a_2e1e, 0x00f0_8a4b),
    (0x000d_1c2b, 0x002e_5b6e),
    (0x002a_1638, 0x006b_4e7a),
    (0x0020_244a, 0x005d_68a8),
    (0x001e_3320, 0x0048_6b4a),
    (0x004a_2a1a, 0x00c0_7a4f),
    (0x0014_303a, 0x005e_8f9c),
];

/// The gradient a title gets: stable across runs.
#[must_use]
pub fn palette_for(title: &str) -> (Rgba, Rgba) {
    let hash = title
        .bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    let (a, b) = PALETTE[hash as usize % PALETTE.len()];
    (rgb(a), rgb(b))
}

/// Generated art for `title`, filling its parent.
pub fn generated(title: &str, with_title: bool, cx: &App) -> AnyElement {
    let theme = Theme::get(cx);
    let (top, bottom) = palette_for(title);
    div()
        .size_full()
        .flex()
        .flex_col()
        .justify_end()
        .p(theme.spacing.md)
        .bg(linear_gradient(
            180.0,
            linear_color_stop(top, 0.0),
            linear_color_stop(bottom, 1.0),
        ))
        .when(with_title, |d| {
            d.child(
                div()
                    .text_color(gpui::white())
                    .text_size(theme.text.body)
                    .font_weight(FontWeight::EXTRA_BOLD)
                    .line_clamp(3)
                    .child(title.to_owned()),
            )
        })
        .into_any_element()
}

/// The cover of a work, filling its parent: the first page of `file` if
/// there is one and it loads, else generated art.
pub fn cover<V: 'static>(
    title: &str,
    file: Option<&Path>,
    images: &Entity<ImageCache>,
    with_title: bool,
    cx: &mut Context<V>,
) -> AnyElement {
    let Some(file) = file else {
        return generated(title, with_title, cx);
    };
    let key = format!("cover:{}", file.display());
    let path = file.to_owned();
    let state = images.update(cx, |cache, cx| {
        cache.request(
            key,
            move || {
                let load: Loader = Arc::new(move || first_page(&path));
                ImageInput::Load(load)
            },
            cx,
        )
    });
    match state {
        ImageState::Ready(image) => img(ImageSource::Render(image))
            .size_full()
            .object_fit(ObjectFit::Cover)
            .into_any_element(),
        ImageState::Loading => {
            let theme = Theme::get(cx);
            div()
                .size_full()
                .bg(theme.colors.placeholder)
                .into_any_element()
        }
        ImageState::Failed(_) => generated(title, with_title, cx),
    }
}

use gpui::prelude::FluentBuilder as _;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cover_is_the_first_page_scaled_into_the_box() {
        let dir = tempfile::tempdir().unwrap();
        let book = dir.path().join("Atlas c01");
        std::fs::create_dir(&book).unwrap();
        let page = image::RgbaImage::from_pixel(1200, 1800, image::Rgba([200, 10, 10, 255]));
        page.save(book.join("001.png")).unwrap();
        image::RgbaImage::from_pixel(10, 10, image::Rgba([0, 0, 0, 255]))
            .save(book.join("002.png"))
            .unwrap();
        let png = first_page(&book).unwrap();
        let decoded = image::load_from_memory(&png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), COVER_BOX);
    }

    #[test]
    fn generated_art_is_stable_per_title() {
        assert_eq!(palette_for("Kite Season"), palette_for("Kite Season"));
    }
}
