// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Covers: the first page of a work's first chapter, scaled down off the
//! UI thread and kept in the image cache. A work on the tracker shows the
//! cover image the tracker provides for it, as metadata of the user's own
//! list entries (sent with the lists) and of the works they look up; it
//! is downloaded through [`Covers`] and decoded off the UI thread too. A
//! work with neither, or an image that does not load, gets generated art:
//! a gradient picked from its title, with the title on it.

use std::{io::Cursor, path::Path, sync::Arc};

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, ImageSource, IntoElement, ObjectFit,
    ParentElement, Rgba, Styled, StyledImage as _, div, img, linear_color_stop, linear_gradient,
    rgb,
};

use tracker::ImageUrl;

use crate::{
    images::{ImageCache, ImageInput, ImageState, Loader},
    services::{covers::Covers, library::Item},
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

/// A cover source: the first page of `file` if there is one, else the
/// tracker's image at `url`, else generated art.
#[must_use]
pub fn source<'a>(file: Option<&'a Path>, url: Option<&'a ImageUrl>) -> Art<'a> {
    match (file, url) {
        (Some(file), _) => Art::File(file),
        (None, Some(url)) => Art::Remote(url),
        (None, None) => Art::Generated,
    }
}

/// The cover source of `item`: its first page on disk, else the cover
/// the tracker sent with its list entry, else generated art.
#[must_use]
pub fn art_of(item: &Item) -> Art<'_> {
    source(item.cover.as_deref(), item.list_cover())
}

/// The banner source of `item`: the wide banner the tracker sent with its
/// list entry, else its cover ([`art_of`]). A page of the work on disk is
/// a portrait image, so the tracker's banner fits the wide slot better.
#[must_use]
pub fn banner_of(item: &Item) -> Art<'_> {
    item.list_banner().map_or_else(|| art_of(item), Art::Remote)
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
    images: &Entity<ImageCache>,
    with_title: bool,
    cx: &mut Context<V>,
) -> AnyElement {
    art(&item.title, art_of(item), images, with_title, cx)
}

/// The banner of `item`, filling its parent, without its title; see
/// [`banner_of`].
pub fn item_banner<V: 'static>(
    item: &Item,
    images: &Entity<ImageCache>,
    cx: &mut Context<V>,
) -> AnyElement {
    art(&item.title, banner_of(item), images, false, cx)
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

/// Helpers for screen tests: a downloader that notes what it is asked
/// for, and list entries with art.
#[cfg(test)]
pub(crate) mod testing {
    use std::sync::{Arc, Mutex, PoisonError};

    use tracker::{ImageUrl, ListEntry};

    use crate::services::covers::{CoverFetch, Covers};

    /// The fictional image host of these helpers.
    pub(crate) const HOST: &str = "img.example.test";

    /// An image address on [`HOST`].
    pub(crate) fn url(path: &str) -> ImageUrl {
        ImageUrl::parse(&format!("https://{HOST}/{path}"), &[HOST]).unwrap()
    }

    /// `entry` with a cover at `list-cover/<id>.png` and a banner at
    /// `list-banner/<id>.png`, `id` being the work's.
    pub(crate) fn with_art(mut entry: ListEntry) -> ListEntry {
        let id = entry.media.id.0;
        entry.cover = Some(url(&format!("list-cover/{id}.png")));
        entry.banner = Some(url(&format!("list-banner/{id}.png")));
        entry
    }

    /// Notes every address it is asked for, and fails, so the screen
    /// falls back to generated art.
    #[derive(Default)]
    pub(crate) struct Recorder(Mutex<Vec<ImageUrl>>);

    impl CoverFetch for Recorder {
        fn fetch(&self, url: &ImageUrl) -> Result<Vec<u8>, String> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(url.clone());
            Err("only noted".into())
        }
    }

    impl Recorder {
        /// A recorder, installed as the app's downloader.
        pub(crate) fn install(cx: &mut gpui::TestAppContext) -> Arc<Self> {
            let r = Arc::new(Self::default());
            let fetch: Arc<dyn CoverFetch> = r.clone();
            cx.update(|cx| cx.set_global(Covers::with(fetch)));
            r
        }

        /// Whether `url` was asked for.
        pub(crate) fn asked(&self, url: &ImageUrl) -> bool {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(url)
        }
    }
}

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

    fn anime_item(entry: tracker::ListEntry) -> Item {
        use crate::services::model::{LocalSnapshot, RemoteSnapshot};
        let remote = RemoteSnapshot {
            entries: vec![entry],
            ..RemoteSnapshot::default()
        };
        crate::services::library::items(
            &LocalSnapshot::default(),
            &remote,
            crate::nav::MediaKind::Anime,
        )
        .remove(0)
    }

    #[test]
    fn a_cover_is_the_file_then_the_list_entrys_then_generated() {
        use tracker::{ListStatus, MediaKind as RKind, fake};
        let bare = fake::entry(RKind::Anime, 5, "Kite Season", ListStatus::Current, 1);
        let plain = anime_item(bare.clone());
        assert_eq!(art_of(&plain), Art::Generated);
        assert_eq!(banner_of(&plain), Art::Generated);

        let mut listed = anime_item(testing::with_art(bare));
        let cover = testing::url("list-cover/5.png");
        let banner = testing::url("list-banner/5.png");
        assert_eq!(art_of(&listed), Art::Remote(&cover));
        assert_eq!(banner_of(&listed), Art::Remote(&banner));

        let file = std::path::PathBuf::from("/library/Kite Season/01.cbz");
        listed.cover = Some(file.clone());
        assert_eq!(art_of(&listed), Art::File(&file), "a file on disk wins");
        assert_eq!(
            banner_of(&listed),
            Art::Remote(&banner),
            "the wide banner fits the wide slot better than a page"
        );

        listed.entry.as_mut().unwrap().banner = None;
        assert_eq!(banner_of(&listed), Art::File(&file), "else the cover");
    }
}
