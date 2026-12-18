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
    AnyElement, App, Context, Div, ElementId, Entity, FontWeight, ImageSource, InteractiveElement,
    IntoElement, ObjectFit, ParentElement, Pixels, Rgba, SharedString, Stateful, Styled,
    StyledImage as _, div, img, linear_color_stop, linear_gradient, px, relative, rgb,
};

use tracker::{ImageUrl, ListStatus};

use crate::{
    images::{ImageCache, ImageInput, ImageState, Loader},
    nav::MediaKind,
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

/// Cover sources in the order they are tried: the first page of `file`,
/// then the tracker's image at `url`. Each one that is missing or does
/// not load gives way to the next; after the last comes generated art.
#[must_use]
pub fn sources<'a>(file: Option<&'a Path>, url: Option<&'a ImageUrl>) -> Vec<Art<'a>> {
    file.map(Art::File)
        .into_iter()
        .chain(url.map(Art::Remote))
        .collect()
}

/// The cover sources of `item`: its first page on disk, then the cover
/// the tracker sent with its list entry, then generated art.
///
/// The list entry is the only tracker source: a work linked to the
/// tracker whose entry is not in the lists the app holds (they have not
/// loaded yet, or the work was taken off them) shows its file or
/// generated art. No other cover address is kept for it.
#[must_use]
pub fn cover_sources(item: &Item) -> Vec<Art<'_>> {
    sources(item.cover.as_deref(), item.list_cover())
}

/// The banner sources of `item`: the wide banner the tracker sent with
/// its list entry, then its cover sources ([`cover_sources`]). A page of
/// the work on disk is a portrait image, so the tracker's banner fits the
/// wide slot better, but a banner that does not load falls back to it.
#[must_use]
pub fn banner_sources(item: &Item) -> Vec<Art<'_>> {
    item.list_banner()
        .map(Art::Remote)
        .into_iter()
        .chain(cover_sources(item))
        .collect()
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
    // Noted now, not when the load runs: a load waiting in the queue when
    // the cache is emptied must not fill it again.
    let generation = fetcher.generation();
    let url = url.clone();
    let key = format!("cover-url:{url}");
    Some(images.update(cx, |cache, cx| {
        cache.request(
            key,
            move || {
                let load: Loader =
                    Arc::new(move || shrink(&fetcher.fetch_since(&url, generation)?));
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

/// Generated art for `title`, filling its parent, its corners rounded by
/// `radius`.
pub fn generated(title: &str, with_title: bool, radius: Pixels, cx: &App) -> AnyElement {
    let theme = Theme::get(cx);
    let (top, bottom) = palette_for(title);
    div()
        .size_full()
        .rounded(radius)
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
    radius: Pixels,
    cx: &mut Context<V>,
) -> AnyElement {
    art(
        title,
        file.map_or(Art::Generated, Art::File),
        images,
        with_title,
        radius,
        cx,
    )
}

/// The cover of `item`, filling its parent; see [`cover_sources`].
pub fn item_cover<V: 'static>(
    item: &Item,
    images: &Entity<ImageCache>,
    with_title: bool,
    radius: Pixels,
    cx: &mut Context<V>,
) -> AnyElement {
    first_of(
        &item.title,
        &cover_sources(item),
        images,
        with_title,
        radius,
        cx,
    )
}

/// The banner of `item`, filling its parent, without its title; see
/// [`banner_sources`].
pub fn item_banner<V: 'static>(
    item: &Item,
    images: &Entity<ImageCache>,
    radius: Pixels,
    cx: &mut Context<V>,
) -> AnyElement {
    first_of(
        &item.title,
        &banner_sources(item),
        images,
        false,
        radius,
        cx,
    )
}

/// A cover from `source`, filling its parent; generated art when it has
/// none or it does not load.
pub fn art<V: 'static>(
    title: &str,
    source: Art<'_>,
    images: &Entity<ImageCache>,
    with_title: bool,
    radius: Pixels,
    cx: &mut Context<V>,
) -> AnyElement {
    first_of(title, &[source], images, with_title, radius, cx)
}

/// The first of `sources` that loads, filling its parent. One still
/// loading shows a placeholder, and the later ones are not asked for yet;
/// one that is missing or fails gives way to the next. Generated art when
/// none loads.
///
/// `radius` rounds the image itself: GPUI clips children to rectangles
/// only, so a rounded parent does not round the art inside it.
pub fn first_of<V: 'static>(
    title: &str,
    sources: &[Art<'_>],
    images: &Entity<ImageCache>,
    with_title: bool,
    radius: Pixels,
    cx: &mut Context<V>,
) -> AnyElement {
    for source in sources {
        match state_of(*source, images, cx) {
            Some(ImageState::Ready(image)) => {
                return img(ImageSource::Render(image))
                    .size_full()
                    .rounded(radius)
                    .object_fit(ObjectFit::Cover)
                    .into_any_element();
            }
            Some(ImageState::Loading) => {
                let theme = Theme::get(cx);
                return div()
                    .size_full()
                    .rounded(radius)
                    .bg(theme.colors.placeholder)
                    .into_any_element();
            }
            Some(ImageState::Failed(_)) | None => {}
        }
    }
    generated(title, with_title, radius, cx)
}

/// A cover card as the grids and shelves draw it: the cover (2:3, rounded,
/// lifted with a shadow under the pointer), up to two lines of title cut
/// with an ellipsis, and a line of metadata. Over the cover, optionally:
/// a rank chip top left, a score chip top right, the list status bottom
/// left and a progress bar along the bottom edge.
///
/// [`CoverCard::render`] gives the card; add its `on_click`.
pub struct CoverCard {
    id: ElementId,
    selector: String,
    width: Pixels,
    art: AnyElement,
    title: SharedString,
    meta: Option<SharedString>,
    rank: Option<SharedString>,
    score: Option<SharedString>,
    status: Option<(ListStatus, MediaKind)>,
    progress: Option<f32>,
    focus: Option<gpui::FocusHandle>,
}

impl CoverCard {
    /// A card `width` wide for `art`, which must be drawn with the cover
    /// radius ([`Radii::md`](crate::theme::Radii::md)). `selector` names
    /// it for tests.
    pub fn new(
        id: impl Into<ElementId>,
        selector: String,
        width: Pixels,
        art: AnyElement,
        title: SharedString,
    ) -> Self {
        Self {
            id: id.into(),
            selector,
            width,
            art,
            title,
            meta: None,
            rank: None,
            score: None,
            status: None,
            progress: None,
            focus: None,
        }
    }

    /// The line under the title.
    #[must_use]
    pub fn meta(mut self, meta: SharedString) -> Self {
        self.meta = Some(meta);
        self
    }

    /// A rank chip ("#3") top left.
    #[must_use]
    pub fn rank(mut self, rank: Option<SharedString>) -> Self {
        self.rank = rank;
        self
    }

    /// A score chip ("84%") top right.
    #[must_use]
    pub fn score(mut self, score: Option<SharedString>) -> Self {
        self.score = score;
        self
    }

    /// The work's list status, named for `tab`.
    #[must_use]
    pub fn status(mut self, status: Option<ListStatus>, tab: MediaKind) -> Self {
        self.status = status.map(|s| (s, tab));
        self
    }

    /// The focus handle the card tracks, as a virtual grid keeps them
    /// ([`CardFocus`](super::layout::CardFocus)); else the card keeps its own.
    #[must_use]
    pub fn focus(mut self, handle: gpui::FocusHandle) -> Self {
        self.focus = Some(handle);
        self
    }

    /// How far along the work is, 0 to 1, as a bar on the cover.
    #[must_use]
    pub fn progress(mut self, fraction: Option<f32>) -> Self {
        self.progress = fraction.map(|f| f.clamp(0.0, 1.0));
        self
    }

    /// The height of a card `width` wide, with or without its meta line,
    /// for rows of a virtual list.
    #[must_use]
    pub fn height(width: Pixels, with_meta: bool, theme: &Theme) -> Pixels {
        let title = theme.text.body * theme.line.card * 2.0;
        let meta = if with_meta {
            META_GAP + theme.text.small * theme.line.base
        } else {
            px(0.0)
        };
        width * 1.5 + theme.spacing.sm + title + meta
    }

    /// The card.
    pub fn render(self, cx: &App) -> Stateful<Div> {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let r = theme.radii.md;
        let group = SharedString::from(format!("cover-card-{}", self.selector));
        let lift = theme.shadows.lift.clone();
        let inset = theme.spacing.sm;
        let status = self
            .status
            .map(|(s, tab)| super::status_badge(s, tab, super::BadgeOn::Art, cx));
        let cover = div()
            .id("cover")
            .relative()
            .flex_none()
            .w(self.width)
            .h(self.width * 1.5)
            .rounded(r)
            .bg(c.placeholder)
            .group_hover(group.clone(), move |s| s.top(px(-4.0)).shadow(lift))
            .child(self.art)
            .when_some(self.rank, |d, rank| {
                d.child(
                    super::overlay_badge(rank, c.text, cx)
                        .absolute()
                        .top(inset)
                        .left(inset),
                )
            })
            .when_some(self.score, |d, score| {
                d.child(
                    super::overlay_badge(score, c.text, cx)
                        .absolute()
                        .top(inset)
                        .right(inset),
                )
            })
            .when_some(status, |d, badge| {
                let selector = format!("{}-status", self.selector);
                d.child(
                    badge
                        .debug_selector(move || selector.clone())
                        .absolute()
                        .left(inset)
                        .bottom(if self.progress.is_some() {
                            BAR_INSET + BAR_HEIGHT + theme.spacing.xs
                        } else {
                            inset
                        }),
                )
            })
            .when_some(self.progress, |d, f| d.child(progress_bar(f, theme)));
        let selector = self.selector.clone();
        let card = div()
            .id(self.id)
            .debug_selector(move || selector.clone())
            .group(group)
            .w(self.width)
            .flex_none()
            .flex()
            .flex_col()
            .rounded(r)
            .cursor_pointer()
            .child(cover)
            .child(
                div()
                    .mt(theme.spacing.sm)
                    .text_size(theme.text.body)
                    .font_weight(theme.weights.medium)
                    .line_height(relative(theme.line.card))
                    .text_color(c.text)
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(self.title),
            )
            .when_some(self.meta, |d, meta| {
                d.child(
                    div()
                        .mt(META_GAP)
                        .text_size(theme.text.small)
                        .line_height(relative(theme.line.base))
                        .text_color(c.text_muted)
                        .truncate()
                        .child(meta),
                )
            });
        let card = match &self.focus {
            Some(h) => card.track_focus(h),
            None => card,
        };
        super::focusable(card, theme)
    }
}

/// Space between a card's title and its meta line: the prototype's 8 px
/// gap less its -3 px margin.
const META_GAP: Pixels = px(5.0);

/// The progress bar's height.
const BAR_HEIGHT: Pixels = px(4.0);
/// The progress bar's inset from the cover's sides and bottom. GPUI
/// clamps a corner to half the bar's height and cannot clip to a rounded
/// cover, so a bar flush with the bottom would poke out of its rounded
/// corners; inset this far, a pill-shaped bar stays inside them.
const BAR_INSET: Pixels = px(6.0);

/// A progress bar `fraction` full, along the bottom of a cover.
fn progress_bar(fraction: f32, theme: &Theme) -> gpui::Div {
    let c = theme.colors;
    div()
        .absolute()
        .left(BAR_INSET)
        .right(BAR_INSET)
        .bottom(BAR_INSET)
        .h(BAR_HEIGHT)
        .rounded(theme.radii.pill)
        .bg(c.progress_track)
        .child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded(theme.radii.pill)
                .bg(c.accent),
        )
}

/// The image cache's state for `source`; `None` for generated art, or a
/// tracker image this instance does not download.
fn state_of<V: 'static>(
    source: Art<'_>,
    images: &Entity<ImageCache>,
    cx: &mut Context<V>,
) -> Option<ImageState> {
    match source {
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
    /// Whether the point `(x, y)` from a corner of a box rounded `r` lies
    /// inside the rounding.
    fn inside_corner(x: f32, y: f32, radius: f32) -> bool {
        x >= radius || y >= radius || (radius - x).hypot(radius - y) <= radius
    }

    #[test]
    fn a_full_progress_bar_stays_inside_the_rounded_cover() {
        let corner = crate::theme::Theme::shelf_dark("sans-serif".into())
            .radii
            .md
            .as_f32();
        let end = super::BAR_HEIGHT.as_f32() / 2.0;
        // The bar's ends are half circles: check points around the end
        // nearest the corner.
        let centre = super::BAR_INSET.as_f32() + end;
        for step in 0..=16_u8 {
            let angle = f32::from(step) * std::f32::consts::TAU / 16.0;
            let (px_x, px_y) = (centre + angle.cos() * end, centre + angle.sin() * end);
            assert!(
                inside_corner(px_x, px_y, corner),
                "({px_x}, {px_y}) is outside a {corner} px corner"
            );
        }
    }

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

    /// Notes the generation each load was asked at.
    #[derive(Default)]
    struct Generations {
        now: std::sync::atomic::AtomicU64,
        asked: std::sync::Mutex<Vec<u64>>,
    }

    impl crate::services::covers::CoverFetch for Generations {
        fn fetch(&self, _: &ImageUrl) -> Result<Vec<u8>, String> {
            Err("use fetch_since".into())
        }

        fn generation(&self) -> u64 {
            self.now.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn fetch_since(&self, _: &ImageUrl, generation: u64) -> Result<Vec<u8>, String> {
            self.asked.lock().unwrap().push(generation);
            Err("noted".into())
        }
    }

    #[gpui::test]
    fn a_cover_load_carries_the_generation_of_its_request(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        let fetch = Arc::new(Generations::default());
        let global: Arc<dyn crate::services::covers::CoverFetch> = fetch.clone();
        cx.update(|cx| cx.set_global(Covers::with(global)));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let probe = cx.new(|_| Probe);
        let url =
            ImageUrl::parse("https://img.example.test/c/2.png", &["img.example.test"]).unwrap();
        probe.update(cx, |_, cx| remote_state(&url, &images, cx));
        // The cache is emptied while the load waits.
        fetch.now.store(1, std::sync::atomic::Ordering::SeqCst);
        cx.run_until_parked();
        assert_eq!(*fetch.asked.lock().unwrap(), [0]);
    }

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
        assert_eq!(cover_sources(&plain), []);
        assert_eq!(banner_sources(&plain), []);

        let mut listed = anime_item(testing::with_art(bare));
        let cover = testing::url("list-cover/5.png");
        let banner = testing::url("list-banner/5.png");
        assert_eq!(cover_sources(&listed), [Art::Remote(&cover)]);
        assert_eq!(
            banner_sources(&listed),
            [Art::Remote(&banner), Art::Remote(&cover)]
        );

        let file = std::path::PathBuf::from("/library/Kite Season/01.cbz");
        listed.cover = Some(file.clone());
        assert_eq!(
            cover_sources(&listed),
            [Art::File(&file), Art::Remote(&cover)],
            "a file on disk first"
        );
        assert_eq!(
            banner_sources(&listed),
            [Art::Remote(&banner), Art::File(&file), Art::Remote(&cover)],
            "the wide banner first, then the cover"
        );

        // A linked work whose entry is not held has only its file.
        listed.entry = None;
        assert_eq!(cover_sources(&listed), [Art::File(&file)]);
        assert_eq!(banner_sources(&listed), [Art::File(&file)]);
    }

    #[gpui::test]
    fn a_banner_that_fails_to_download_gives_way_to_the_file(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        use tracker::{ListStatus, MediaKind as RKind, fake};
        crate::ui::library::tests::init(cx);
        let recorder = testing::Recorder::install(cx);
        let dir = tempfile::tempdir().unwrap();
        let book = dir.path().join("Kite Season 01");
        std::fs::create_dir(&book).unwrap();
        image::RgbaImage::from_pixel(60, 90, image::Rgba([200, 10, 10, 255]))
            .save(book.join("001.png"))
            .unwrap();
        let mut item = anime_item(testing::with_art(fake::entry(
            RKind::Anime,
            5,
            "Kite Season",
            ListStatus::Current,
            1,
        )));
        item.cover = Some(book);
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let probe = cx.new(|_| Probe);
        let draw = |cx: &mut gpui::TestAppContext| {
            probe.update(cx, |_, cx| {
                item_banner(&item, &images, gpui::px(0.0), cx);
            });
            cx.run_until_parked();
        };
        // The banner is asked for and fails; then the file is read.
        draw(cx);
        draw(cx);
        draw(cx);
        assert!(recorder.asked(&testing::url("list-banner/5.png")));
        assert!(
            !recorder.asked(&testing::url("list-cover/5.png")),
            "the file comes before the list cover"
        );
        assert!(
            images.read_with(cx, |c, _| c.used_bytes()) > 0,
            "the file on disk is drawn"
        );
    }
}
