// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Covers: the first page of a work's first chapter, scaled down off the
//! UI thread and kept in the image cache. A work on the tracker shows the
//! cover image the tracker provides for it, as metadata of the user's own
//! list entries and of the works they look up; it is downloaded through
//! [`Covers`] and decoded off the UI thread too. A work with neither, or
//! an image that does not load, gets generated art: a gradient picked
//! from its title, with the title on it.

use std::{io::Cursor, path::Path, sync::Arc};

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, ImageSource, IntoElement, ObjectFit,
    ParentElement, Rgba, Styled, StyledImage as _, div, img, linear_color_stop, linear_gradient,
    rgb,
};

use tracker::ImageUrl;

use crate::{
    images::{ImageCache, ImageInput, ImageState, Loader},
    services::{Services, covers::Covers, library::Item},
    theme::Theme,
};

/// Where a cover comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Art<'a> {
    /// The first page of this book on disk.
    File(&'a Path),
    /// The image the tracker provides at this address.
    Remote(&'a ImageUrl),
    /// Nothing: generated art.
    Generated,
}

/// The cover source of `item`: its first page on disk, else the cover a
/// catalogue read found for it, else generated art.
#[must_use]
pub fn art_of<'a>(item: &'a Item, services: &'a Services) -> Art<'a> {
    if let Some(file) = item.cover.as_deref() {
        return Art::File(file);
    }
    item.remote
        .and_then(|r| services.cover_url(r))
        .map_or(Art::Generated, Art::Remote)
}

/// The image cache's state for the tracker cover at `url`: downloaded
/// through the [`Covers`] global and decoded off the UI thread. `None`
/// when this instance downloads no covers.
pub fn remote_state<V: 'static>(
    url: &ImageUrl,
    images: &Entity<ImageCache>,
    cx: &mut Context<V>,
) -> Option<ImageState> {
    let fetcher = Covers::get(cx)?;
    let url = url.clone();
    let key = format!("cover-url:{url}");
    Some(images.update(cx, |cache, cx| {
        cache.request(
            key,
            move || {
                let load: Loader = Arc::new(move || shrink(&fetcher.fetch(&url)?));
                ImageInput::Load(load)
            },
            cx,
        )
    }))
}

/// Largest side a cover is kept at, in pixels: sharp at twice the
/// detail page's size, and about 0.6 MB decoded.
pub const COVER_BOX: (u32, u32) = (420, 630);

/// Reads the first page of the book at `path` and shrinks it to
/// [`COVER_BOX`], as PNG bytes for the image cache.
fn first_page(path: &Path) -> Result<Vec<u8>, String> {
    let book = reader::open(path, reader::BookLimits::default()).map_err(|e| e.to_string())?;
    let bytes = book.read_page(0).map_err(|e| e.to_string())?;
    shrink(&bytes)
}

/// Decodes `bytes` within the reader's limits and shrinks the image to
/// fit [`COVER_BOX`], as PNG bytes for the image cache.
fn shrink(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let target = reader::TargetSize {
        max_width: COVER_BOX.0,
        max_height: COVER_BOX.1,
    };
    let page = reader::decode(bytes, Some(target), &reader::ImageLimits::default())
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
    art(
        title,
        file.map_or(Art::Generated, Art::File),
        images,
        with_title,
        cx,
    )
}

/// The cover of `item`, filling its parent; see [`art_of`].
pub fn item_cover<V: 'static>(
    item: &Item,
    services: &Entity<Services>,
    images: &Entity<ImageCache>,
    with_title: bool,
    cx: &mut Context<V>,
) -> AnyElement {
    let url = match art_of(item, services.read(cx)) {
        Art::Remote(url) => Some(url.clone()),
        _ => None,
    };
    match url {
        Some(url) => art(&item.title, Art::Remote(&url), images, with_title, cx),
        None => cover(&item.title, item.cover.as_deref(), images, with_title, cx),
    }
}

/// A cover from `source`, filling its parent; generated art when it has
/// none or it does not load.
pub fn art<V: 'static>(
    title: &str,
    source: Art<'_>,
    images: &Entity<ImageCache>,
    with_title: bool,
    cx: &mut Context<V>,
) -> AnyElement {
    let state = match source {
        Art::Generated => None,
        Art::Remote(url) => remote_state(url, images, cx),
        Art::File(file) => {
            let key = format!("cover:{}", file.display());
            let path = file.to_owned();
            Some(images.update(cx, |cache, cx| {
                cache.request(
                    key,
                    move || {
                        let load: Loader = Arc::new(move || first_page(&path));
                        ImageInput::Load(load)
                    },
                    cx,
                )
            }))
        }
    };
    let Some(state) = state else {
        return generated(title, with_title, cx);
    };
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

    struct Fixed(Result<Vec<u8>, String>);

    impl crate::services::covers::CoverFetch for Fixed {
        fn fetch(&self, _: &ImageUrl) -> Result<Vec<u8>, String> {
            self.0.clone()
        }
    }

    struct Probe;

    fn state_with(
        fetch: Option<Fixed>,
        cx: &mut gpui::TestAppContext,
    ) -> Option<crate::images::ImageState> {
        use gpui::AppContext as _;
        if let Some(f) = fetch {
            cx.update(|cx| cx.set_global(Covers::with(Arc::new(f))));
        }
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let probe = cx.new(|_| Probe);
        let url =
            ImageUrl::parse("https://img.example.test/c/1.png", &["img.example.test"]).unwrap();
        let ask = |cx: &mut gpui::TestAppContext| {
            probe.update(cx, |_, cx| remote_state(&url, &images, cx))
        };
        let first = ask(cx);
        cx.run_until_parked();
        first.as_ref()?;
        ask(cx)
    }

    #[gpui::test]
    fn a_tracker_cover_that_fails_to_download_falls_back(cx: &mut gpui::TestAppContext) {
        let state = state_with(Some(Fixed(Err("the image server answered 404".into()))), cx);
        assert!(matches!(state, Some(ImageState::Failed(_))), "{state:?}");
    }

    #[gpui::test]
    fn a_tracker_cover_that_is_not_an_image_falls_back(cx: &mut gpui::TestAppContext) {
        let state = state_with(Some(Fixed(Ok(b"<html>no</html>".to_vec()))), cx);
        assert!(matches!(state, Some(ImageState::Failed(_))), "{state:?}");
    }

    #[gpui::test]
    fn a_tracker_cover_is_decoded_into_the_cache(cx: &mut gpui::TestAppContext) {
        let png = crate::images::decode::tests::png(1200, 1800);
        let state = state_with(Some(Fixed(Ok(png))), cx);
        let Some(ImageState::Ready(image)) = state else {
            panic!("{state:?}");
        };
        let size = image.size(0);
        assert_eq!(
            (size.width.0, size.height.0),
            (420, 630),
            "shrunk into the cover box"
        );
    }

    #[gpui::test]
    fn without_a_downloader_tracker_covers_are_generated(cx: &mut gpui::TestAppContext) {
        assert!(state_with(None, cx).is_none());
    }

    #[test]
    fn a_tracker_cover_is_shrunk_into_the_box() {
        let big = image::RgbaImage::from_pixel(1200, 1800, image::Rgba([10, 200, 10, 255]));
        let mut bytes = Vec::new();
        big.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        let png = shrink(&bytes).unwrap();
        let decoded = image::load_from_memory(&png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), COVER_BOX);
    }

    #[test]
    fn generated_art_is_stable_per_title() {
        assert_eq!(palette_for("Kite Season"), palette_for("Kite Season"));
    }

    #[gpui::test]
    fn a_list_entry_shows_the_cover_a_catalogue_read_found(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        use tracker::{ListStatus, MediaKind as RKind, fake};

        use crate::services::{
            model::{LocalSnapshot, RemoteSnapshot},
            worker::Event,
        };
        let remote = RemoteSnapshot {
            entries: vec![fake::entry(
                RKind::Anime,
                5,
                "Kite Season",
                ListStatus::Current,
                1,
            )],
            ..RemoteSnapshot::default()
        };
        let item = crate::services::library::items(
            &LocalSnapshot::default(),
            &remote,
            crate::nav::MediaKind::Anime,
        )
        .remove(0);
        let services = cx.new(|_| Services::detached());
        services.read_with(cx, |s, _| assert_eq!(art_of(&item, s), Art::Generated));
        let url =
            ImageUrl::parse("https://img.example.test/c/5.png", &["img.example.test"]).unwrap();
        let key = item.remote.unwrap();
        let u = url.clone();
        services.update(cx, |s, cx| s.apply(Event::Upstream(vec![(key, u)]), cx));
        services.read_with(cx, |s, _| assert_eq!(art_of(&item, s), Art::Remote(&url)));
    }
}
