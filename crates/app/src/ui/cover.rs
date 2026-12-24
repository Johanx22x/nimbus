// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Covers. A work on the tracker shows the cover image the tracker
//! provides for it, as metadata of the user's own list entries (sent with
//! the lists) and of the works they look up; it is downloaded through
//! [`Covers`] and decoded off the UI thread. A work on disk that is not
//! linked to the tracker, or whose tracker image does not load, shows the
//! first page of its first chapter, scaled down off the UI thread and
//! kept in the image cache. A work with neither, or with images that do
//! not load, gets generated art: a gradient picked from its title, with
//! the title on it. The order is one rule, [`sources()`], for every screen.

use std::{path::Path, sync::Arc};

use gpui::{
    AnyElement, App, Context, Corners, Div, ElementId, Entity, FontWeight, ImageSource,
    InteractiveElement, IntoElement, ObjectFit, ParentElement, Pixels, RenderImage, Rgba,
    SharedString, Stateful, Styled, StyledImage as _, div, img, linear_color_stop, linear_gradient,
    px, relative, rgb,
};

use tracker::{ImageUrl, ListStatus};

use super::art_frame::round;
use crate::{
    images::{
        ImageCache, ImageInput, ImageState,
        art::{self, Kind},
    },
    nav::MediaKind,
    services::{covers::Covers, library::Item},
    theme::Theme,
};

/// Where a cover comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Art<'a> {
    /// The first page of this book on disk.
    File(&'a Path),
    /// The image the tracker provides at this address.
    Remote(&'a ImageUrl),
    /// Nothing: generated art.
    Generated,
}

/// Cover sources in the order they are tried, the one rule every screen
/// follows: the tracker's image at `url`, then the first page of `file`.
/// A work linked to the tracker keeps the tracker's cover once files of
/// it are on disk, whatever their first page shows; its file stands in
/// only when that image does not load, and is the cover of a work the
/// tracker does not know. Each one that is missing or does not load
/// gives way to the next; after the last comes generated art.
#[must_use]
pub fn sources<'a>(file: Option<&'a Path>, url: Option<&'a ImageUrl>) -> Vec<Art<'a>> {
    url.map(Art::Remote)
        .into_iter()
        .chain(file.map(Art::File))
        .collect()
}

/// The cover sources of `item` ([`sources()`]): the cover the tracker sent
/// with its list entry, or the one kept with its link
/// ([`Item::tracker_cover`]), then its first page on disk, then generated
/// art.
///
/// A work linked to the tracker whose entry is not in the lists the app
/// holds (they have not loaded yet, or the work was taken off them) shows
/// the cover kept with its link, if a sync or a page ever saw one; else
/// its file or generated art, unless the screen has the tracker's cover
/// from elsewhere and passes it to [`sources()`] itself, as the work page
/// does with the page it read.
#[must_use]
pub fn cover_sources(item: &Item) -> Vec<Art<'_>> {
    cover_sources_or(item, None)
}

/// [`cover_sources`], with `known` as the tracker's cover when the list
/// entry is not held: the cover of the entry `item` is linked to, as the
/// screen read it, before the one kept with the link.
#[must_use]
pub fn cover_sources_or<'a>(item: &'a Item, known: Option<&'a ImageUrl>) -> Vec<Art<'a>> {
    // A cover the screen read now is fresher than the one kept with the
    // link, which only a sync or an earlier page wrote.
    let kept = item.local.as_ref().and_then(|l| l.link_cover.as_ref());
    sources(item.cover.as_deref(), item.list_cover().or(known).or(kept))
}

/// The banner sources of `item`: the wide banner the tracker sent with
/// its list entry, then its cover sources ([`cover_sources`]). A cover is
/// a portrait image, so the tracker's banner fits the wide slot better,
/// but a banner that does not load falls back to them.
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
    remote_state_as(url, Kind::Cover, images, cx)
}

/// [`remote_state`] for the tracker image at `url` drawn as `kind`: each
/// kind has its own size and cache key ([`crate::images::art`]).
pub fn remote_state_as<V: 'static>(
    url: &ImageUrl,
    kind: Kind,
    images: &Entity<ImageCache>,
    cx: &mut Context<V>,
) -> Option<ImageState> {
    let fetcher = Covers::get(cx)?;
    // Noted now, not when the load runs: a load waiting in the queue when
    // the cache is emptied must not fill it again.
    let generation = fetcher.generation();
    let target = kind.target(images.read(cx).scale());
    let key = remote_key(url, kind, images.read(cx));
    let url = url.clone();
    Some(images.update(cx, |cache, cx| {
        cache.request(
            key.clone(),
            move || {
                ImageInput::Job(art::remote_kind_job(
                    url, key, kind, target, fetcher, generation,
                ))
            },
            cx,
        )
    }))
}

/// The image cache key of the tracker image at `url` drawn as `kind` at
/// the cache's display scale.
#[must_use]
pub fn remote_key(url: &ImageUrl, kind: Kind, images: &ImageCache) -> String {
    art::key(kind, kind.target(images.scale()), &format!("url:{url}"))
}

/// The encoded first page of the book at `path`; [`art::file_job`]
/// fits it into its box.
fn first_page(path: &Path) -> Result<Vec<u8>, String> {
    let book = reader::open(path, reader::BookLimits::default()).map_err(|e| e.to_string())?;
    book.read_page(0).map_err(|e| e.to_string())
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
pub fn generated(
    title: &str,
    with_title: bool,
    radius: impl Into<Corners<Pixels>>,
    cx: &App,
) -> AnyElement {
    let theme = Theme::get(cx);
    let (top, bottom) = palette_for(title);
    round(div().size_full(), radius.into())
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
    radius: impl Into<Corners<Pixels>>,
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
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> AnyElement {
    item_cover_or(item, None, images, with_title, radius, cx)
}

/// [`item_cover`] with the tracker's cover `known` when the list entry is
/// not held; see [`cover_sources_or`].
pub fn item_cover_or<V: 'static>(
    item: &Item,
    known: Option<&ImageUrl>,
    images: &Entity<ImageCache>,
    with_title: bool,
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> AnyElement {
    first_of_toned(
        &item.title,
        &cover_sources_or(item, known),
        item.list_cover_color(),
        images,
        with_title,
        radius,
        cx,
    )
}

/// What a banner slot shows; see [`banner`].
pub struct Banner {
    /// The image, its placeholder while it loads, or generated art,
    /// filling its parent.
    pub art: AnyElement,
    /// Whether `art` is the work's portrait cover standing in for a
    /// missing banner. `art` then already draws it as a backdrop: the
    /// cover decoded tiny ([`Kind::Backdrop`]) so it blurs over the band,
    /// darkened, with the sharp cover as a rounded tile on top.
    pub from_cover: bool,
}

/// The banner of `item`, filling its parent, without its title, its
/// corners rounded by `radius`; see [`banner_sources`].
pub fn item_banner<V: 'static>(
    item: &Item,
    images: &Entity<ImageCache>,
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> AnyElement {
    item_banner_art(item, images, radius, cx).art
}

/// [`item_banner`], saying whether the cover stands in for the banner.
pub fn item_banner_art<V: 'static>(
    item: &Item,
    images: &Entity<ImageCache>,
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> Banner {
    banner(
        &item.title,
        item.list_banner(),
        &cover_sources(item),
        images,
        radius,
        cx,
    )
}

/// [`item_banner`] without the sharp cover tile: see [`banner_wash`].
pub fn item_banner_wash<V: 'static>(
    item: &Item,
    images: &Entity<ImageCache>,
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> AnyElement {
    item_banner_wash_or(item, None, images, radius, cx)
}

/// [`item_banner_wash`] with the tracker's cover `known` when the list
/// entry is not held; see [`cover_sources_or`].
pub fn item_banner_wash_or<V: 'static>(
    item: &Item,
    known: Option<&ImageUrl>,
    images: &Entity<ImageCache>,
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> AnyElement {
    banner_with(
        &item.title,
        item.list_banner(),
        Kind::Banner,
        &cover_sources_or(item, known),
        false,
        images,
        radius,
        cx,
    )
    .art
}

/// A banner slot: the wide image at `wide` at banner size
/// ([`Kind::Banner`]); when there is none or it does not load, the first
/// of `covers` that loads as a blurred backdrop ([`Kind::Backdrop`]) with
/// the sharp cover as a tile on it; else generated art without its title.
/// `radius` rounds the slot's corners.
pub fn banner<V: 'static>(
    title: &str,
    wide: Option<&ImageUrl>,
    covers: &[Art<'_>],
    images: &Entity<ImageCache>,
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> Banner {
    banner_with(title, wide, Kind::Banner, covers, true, images, radius, cx)
}

/// [`banner`] for a banner drawn at the top of a card rather than across
/// a page: the wide image is decoded at the card's size and cropped as
/// the card shows it ([`Kind::CardBanner`]), so a screen of cards holds a
/// fraction of what full-size banners would weigh.
pub fn card_banner<V: 'static>(
    title: &str,
    wide: Option<&ImageUrl>,
    covers: &[Art<'_>],
    images: &Entity<ImageCache>,
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> Banner {
    banner_with(
        title,
        wide,
        Kind::CardBanner,
        covers,
        true,
        images,
        radius,
        cx,
    )
}

/// [`banner`] whose backdrop is the darkened wash alone, without the
/// sharp cover tile: for pages that draw the cover themselves next to
/// the banner, such as a work's page.
pub fn banner_wash<V: 'static>(
    title: &str,
    wide: Option<&ImageUrl>,
    covers: &[Art<'_>],
    images: &Entity<ImageCache>,
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> Banner {
    banner_with(title, wide, Kind::Banner, covers, false, images, radius, cx)
}

#[allow(clippy::too_many_arguments)] // The variants above name them.
fn banner_with<V: 'static>(
    title: &str,
    wide: Option<&ImageUrl>,
    wide_kind: Kind,
    covers: &[Art<'_>],
    with_tile: bool,
    images: &Entity<ImageCache>,
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> Banner {
    let radius = radius.into();
    let mut sources: Vec<(Art<'_>, Kind)> = Vec::with_capacity(covers.len() + 1);
    sources.extend(wide.map(|url| (Art::Remote(url), wide_kind)));
    sources.extend(covers.iter().map(|art| (*art, Kind::Backdrop)));
    let (art, shown) = pick(title, &sources, None, images, false, radius, cx);
    match shown.map(|i| sources[i]) {
        Some((source, Kind::Backdrop)) => Banner {
            art: backdrop(art, with_tile.then_some(source), images, radius, cx),
            from_cover: true,
        },
        _ => Banner {
            art,
            from_cover: false,
        },
    }
}

/// How much of the window background is laid over a cover's blurred
/// wash: enough to keep it a backdrop, not a picture.
const BACKDROP_SHADE: f32 = 0.6;

/// The sharp tile's share of the band's height.
const TILE_HEIGHT: f32 = 0.8;

/// The sharp cover tile in a band of `slot`: a 2:3 tile [`TILE_HEIGHT`]
/// of the height, narrowed (still 2:3) when the band is too narrow for
/// it. GPUI does not size an image from its aspect ratio, so the width
/// is set from the height.
#[must_use]
fn tile_size(slot: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
    let height = (slot.height * TILE_HEIGHT).min(slot.width * TILE_HEIGHT * 1.5);
    gpui::size(height * (2.0 / 3.0), height)
}

/// A cover standing in for a banner: `wash`, the cover decoded tiny and
/// so blurred when stretched over the band, darkened with the window
/// background, and, given a `tile` source, the sharp cover from it as a
/// rounded tile in the middle once it has loaded. `wash` is already
/// rounded by `radius`; the shade over it is rounded the same.
fn backdrop<V: 'static>(
    wash: AnyElement,
    tile: Option<Art<'_>>,
    images: &Entity<ImageCache>,
    radius: Corners<Pixels>,
    cx: &mut Context<V>,
) -> AnyElement {
    let tile = match tile.and_then(|source| state_of(source, Kind::Cover, images, cx)) {
        Some(ImageState::Ready(image)) => Some(image),
        _ => None,
    };
    let theme = Theme::get(cx);
    let mut shade = theme.colors.background;
    shade.a = BACKDROP_SHADE;
    div()
        .relative()
        .size_full()
        .overflow_hidden()
        .child(div().absolute().inset_0().child(wash))
        .child(round(div().absolute().inset_0(), radius).bg(shade))
        .when_some(tile, |d, image| {
            let corner = theme.radii.md;
            d.child(
                crate::ui::layout::measured(move |slot, _, _| {
                    let tile = tile_size(slot);
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            img(ImageSource::Render(image))
                                .debug_selector(|| "backdrop-tile".into())
                                .flex_none()
                                .w(tile.width)
                                .h(tile.height)
                                .rounded(corner)
                                .object_fit(ObjectFit::Cover),
                        )
                })
                .absolute()
                .inset_0(),
            )
        })
        .into_any_element()
}

/// A cover from `source`, filling its parent; generated art when it has
/// none or it does not load.
pub fn art<V: 'static>(
    title: &str,
    source: Art<'_>,
    images: &Entity<ImageCache>,
    with_title: bool,
    radius: impl Into<Corners<Pixels>>,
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
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> AnyElement {
    first_of_toned(title, sources, None, images, with_title, radius, cx)
}

/// [`first_of`] for art whose dominant colour the tracker sent (`tone`,
/// [`tracker::CoverImages::color`]): its placeholder takes that colour
/// until the art has been downloaded once, and its own colour after.
pub fn first_of_toned<V: 'static>(
    title: &str,
    sources: &[Art<'_>],
    tone: Option<tracker::Rgb>,
    images: &Entity<ImageCache>,
    with_title: bool,
    radius: impl Into<Corners<Pixels>>,
    cx: &mut Context<V>,
) -> AnyElement {
    let sources: Vec<_> = sources.iter().map(|art| (*art, Kind::Cover)).collect();
    pick(title, &sources, tone, images, with_title, radius.into(), cx).0
}

/// How much of a placeholder is its art's colour; the rest is the
/// surface under it. Muted, so a grid of placeholders does not flash
/// and the badges drawn over a cover stay readable while it loads.
pub const PLACEHOLDER_TONE: f32 = 0.4;

/// What a cover still loading is filled with: its resized copy's colour
/// when one is on disk (`seen`), else the colour the tracker sent
/// (`tone`), each mixed with the surface ([`PLACEHOLDER_TONE`]); else the
/// theme's placeholder.
#[must_use]
pub fn placeholder_fill(seen: Option<Rgba>, tone: Option<tracker::Rgb>, theme: &Theme) -> Rgba {
    let tone = tone.map(|tracker::Rgb(r, g, b)| rgb(u32::from_be_bytes([0, r, g, b])));
    let Some(colour) = seen.or(tone) else {
        return theme.colors.placeholder;
    };
    let under = theme.colors.surface;
    let mix = |a: f32, b: f32| a * PLACEHOLDER_TONE + b * (1.0 - PLACEHOLDER_TONE);
    Rgba {
        r: mix(colour.r, under.r),
        g: mix(colour.g, under.g),
        b: mix(colour.b, under.b),
        a: 1.0,
    }
}

/// [`placeholder_fill`] for `source` drawn as `kind`, looking its
/// thumbnail's colour up in `images`.
fn loading_fill(
    source: Art<'_>,
    kind: Kind,
    tone: Option<tracker::Rgb>,
    images: &ImageCache,
    cx: &App,
) -> Rgba {
    let seen = key_of(source, kind, images)
        .and_then(|key| images.placeholder_color(&key))
        .map(gpui::Hsla::to_rgb);
    placeholder_fill(seen, tone, Theme::get(cx))
}

/// [`first_of`] with a kind per source. Returns the element and which
/// source it shows (or is loading), `None` for generated art.
fn pick<V: 'static>(
    title: &str,
    sources: &[(Art<'_>, Kind)],
    tone: Option<tracker::Rgb>,
    images: &Entity<ImageCache>,
    with_title: bool,
    radius: Corners<Pixels>,
    cx: &mut Context<V>,
) -> (AnyElement, Option<usize>) {
    for (i, (source, kind)) in sources.iter().enumerate() {
        match state_of(*source, *kind, images, cx) {
            Some(ImageState::Ready(image)) => {
                #[cfg(test)]
                testing::note(title, *kind, Some(&image));
                return (image_fill(image, radius).into_any_element(), Some(i));
            }
            Some(ImageState::Loading) => {
                #[cfg(test)]
                testing::note(title, *kind, None);
                let fill = loading_fill(*source, *kind, tone, images.read(cx), cx);
                let element = round(div().size_full(), radius).bg(fill).into_any_element();
                return (element, Some(i));
            }
            Some(ImageState::Failed(_)) | None => {}
        }
    }
    (generated(title, with_title, radius, cx), None)
}

/// `image` filling its parent, cover-fitted and cropped, rounded as
/// `corners`, whatever its own shape.
///
/// GPUI gives an image without an aspect ratio of its own the image's,
/// and when the layout sizes the parent's children before the parent's
/// height is known (a flex item's content), the image's height then
/// follows its width at that ratio: a tall cover grew past its card onto
/// the title under it. Placed absolutely, the image takes no part in its
/// parent's layout and fills exactly the box the parent has.
pub(crate) fn image_fill(image: Arc<RenderImage>, corners: Corners<Pixels>) -> gpui::Img {
    round(
        img(ImageSource::Render(image))
            .absolute()
            .inset_0()
            .size_full(),
        corners,
    )
    .object_fit(ObjectFit::Cover)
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
    quick: Option<AnyElement>,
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
            quick: None,
        }
    }

    /// A quick action along the bottom of the cover, shown while the card
    /// is hovered, as the prototype's `.quick`. The action stops its own
    /// click from opening the card.
    #[must_use]
    pub fn quick(mut self, action: Option<AnyElement>) -> Self {
        self.quick = action;
        self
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

    /// How far along the work is, 0 to 1, as a bar on the cover. Nothing
    /// done yet draws no bar, and neither does a planned work (see
    /// [`CoverCard::status`]): an empty track reads as broken.
    #[must_use]
    pub fn progress(mut self, fraction: Option<f32>) -> Self {
        self.progress = fraction.map(|f| f.clamp(0.0, 1.0)).filter(|f| *f > 0.0);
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
    pub fn render(mut self, cx: &App) -> Stateful<Div> {
        let theme = Theme::get(cx);
        let c = theme.colors;
        let r = theme.radii.md;
        let group = SharedString::from(format!("cover-card-{}", self.selector));
        let lift = theme.shadows.lift.clone();
        let inset = theme.spacing.sm;
        if matches!(self.status, Some((ListStatus::Planning, _))) {
            self.progress = None;
        }
        let status = self
            .status
            .map(|(s, tab)| super::status_badge(s, tab, super::BadgeOn::Art, cx));
        let cover = div()
            .id("cover")
            .relative()
            .flex_none()
            .w(self.width)
            .h(self.width * 1.5)
            // No fill under the art: it always fills the box itself, and a
            // fill with its corners would fringe them.
            .rounded(r)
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
            .when_some(self.progress, |d, f| {
                let selector = format!("{}-bar", self.selector);
                d.child(progress_bar(f, theme).debug_selector(move || selector.clone()))
            })
            .children(self.quick.map(|a| quick_slot(a, &group, inset)));
        let selector = self.selector.clone();
        // Names the drawn title, so tests can tell which one is shown;
        // built only when the selector is asked for.
        let title_selector = (self.selector.clone(), self.title.clone());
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
                    .debug_selector(move || {
                        format!("{}-title:{}", title_selector.0, title_selector.1)
                    })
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

/// Where a card's quick action sits: along the bottom of the cover,
/// shown while the card (`group`) is hovered.
fn quick_slot(action: AnyElement, group: &SharedString, inset: Pixels) -> gpui::Div {
    div()
        .absolute()
        .left(inset)
        .right(inset)
        .bottom(px(10.0))
        .opacity(0.0)
        .group_hover(group.clone(), |s| s.opacity(1.0))
        .child(action)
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

/// The image cache's state for `source` drawn as `kind`; `None` for
/// generated art, or a tracker image this instance does not download.
fn state_of<V: 'static>(
    source: Art<'_>,
    kind: Kind,
    images: &Entity<ImageCache>,
    cx: &mut Context<V>,
) -> Option<ImageState> {
    match source {
        Art::Generated => None,
        Art::Remote(url) => remote_state_as(url, kind, images, cx),
        Art::File(file) => {
            let target = kind.target(images.read(cx).scale());
            let key = file_key(file, kind, images.read(cx));
            let path = file.to_owned();
            // Resized copies of books are kept with the covers' when this
            // instance keeps those.
            let fetch = Covers::get(cx);
            Some(images.update(cx, |cache, cx| {
                cache.request(
                    key.clone(),
                    move || ImageInput::Job(art::file_job(path, key, target, fetch, first_page)),
                    cx,
                )
            }))
        }
    }
}

/// The image cache key of the first page of the book at `file`, drawn as
/// `kind` at the cache's display scale.
fn file_key(file: &Path, kind: Kind, images: &ImageCache) -> String {
    art::key(
        kind,
        kind.target(images.scale()),
        &format!("file:{}", file.display()),
    )
}

/// The image cache key of `source` drawn as `kind`; `None` for generated
/// art.
fn key_of(source: Art<'_>, kind: Kind, images: &ImageCache) -> Option<String> {
    match source {
        Art::Generated => None,
        Art::Remote(url) => Some(remote_key(url, kind, images)),
        Art::File(file) => Some(file_key(file, kind, images)),
    }
}

/// The image cache key of `source` drawn as `kind`, and the job that
/// loads it, as the cover helpers ask for it: for a screen to hand to
/// [`ImageCache::prefetch`], and to look its placeholder colour up with
/// [`ImageCache::placeholder_color`]. `None` for generated art, and for a
/// tracker image when this instance downloads none.
pub fn request_for(
    source: Art<'_>,
    kind: Kind,
    images: &ImageCache,
    cx: &App,
) -> Option<(SharedString, crate::images::Job)> {
    let target = kind.target(images.scale());
    match source {
        Art::Generated => None,
        Art::Remote(url) => {
            let fetcher = Covers::get(cx)?;
            let generation = fetcher.generation();
            let key = remote_key(url, kind, images);
            let job =
                art::remote_kind_job(url.clone(), key.clone(), kind, target, fetcher, generation);
            Some((key.into(), job))
        }
        Art::File(file) => {
            let key = file_key(file, kind, images);
            let job = art::file_job(
                file.to_owned(),
                key.clone(),
                target,
                Covers::get(cx),
                first_page,
            );
            Some((key.into(), job))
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

    thread_local! {
        /// What [`super::pick`] drew since [`drawn`] last took it.
        static DRAWN: std::cell::RefCell<Vec<Drawn>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Art [`super::pick`] drew: the work's title, the kind of art and,
    /// once loaded, the image's width and the red of its first pixel.
    pub(crate) type Drawn = (String, super::Kind, Option<(i32, u8)>);

    /// Notes that art for `title` was drawn as `kind`: `image`, or its
    /// placeholder while it loads.
    pub(crate) fn note(title: &str, kind: super::Kind, image: Option<&gpui::RenderImage>) {
        let shown = image.map(|image| {
            // GPUI's pixels are BGRA.
            let red = image.as_bytes(0).and_then(|b| b.get(2).copied());
            (image.size(0).width.0, red.unwrap_or_default())
        });
        DRAWN.with(|d| d.borrow_mut().push((title.to_owned(), kind, shown)));
    }

    /// What was drawn since the last call, in order.
    pub(crate) fn drawn() -> Vec<Drawn> {
        DRAWN.with(|d| std::mem::take(&mut *d.borrow_mut()))
    }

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
    use std::sync::Arc;

    #[test]
    fn a_placeholder_takes_the_colour_of_its_thumbnail_then_the_trackers() {
        use super::{PLACEHOLDER_TONE, placeholder_fill};
        let theme = crate::theme::Theme::shelf_dark("sans-serif".into());
        let surface = theme.colors.surface;
        let mixed = |c: f32, s: f32| c * PLACEHOLDER_TONE + s * (1.0 - PLACEHOLDER_TONE);
        let close = |a: gpui::Rgba, r: f32, g: f32, b: f32| {
            assert!(
                (a.r - r).abs() < 0.01 && (a.g - g).abs() < 0.01 && (a.b - b).abs() < 0.01,
                "{a:?}"
            );
            assert!((a.a - 1.0).abs() < f32::EPSILON);
        };
        let red = gpui::Rgba {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let blue = tracker::Rgb(0, 0, 255);

        // The thumbnail's colour wins: it is what the image will look like.
        let seen = placeholder_fill(Some(red), Some(blue), &theme);
        close(
            seen,
            mixed(1.0, surface.r),
            mixed(0.0, surface.g),
            mixed(0.0, surface.b),
        );
        // Never downloaded: the tracker's colour.
        let sent = placeholder_fill(None, Some(blue), &theme);
        close(
            sent,
            mixed(0.0, surface.r),
            mixed(0.0, surface.g),
            mixed(1.0, surface.b),
        );
        // Neither: the theme's grey, as before.
        assert_eq!(
            placeholder_fill(None, None, &theme),
            theme.colors.placeholder
        );
    }

    #[gpui::test]
    fn a_loading_cover_looks_its_thumbnail_colour_up_by_its_key(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;

        use super::{Art, ImageCache, Kind, loading_fill, placeholder_fill, remote_key};
        use crate::ui::cover::testing::url;
        cx.update(|cx| cx.set_global(crate::theme::Theme::shelf_dark("sans-serif".into())));
        let images = cx.new(|_| ImageCache::new(1024 * 1024));
        let cover = url("list-cover/1.png");
        let other = url("list-cover/2.png");
        let key = images.read_with(cx, |i, _| remote_key(&cover, Kind::Cover, i));
        images.update(cx, |i, _| {
            i.set_tones(Arc::new(move |k| (k == key).then_some([0, 255, 0])));
        });
        let tracker = Some(tracker::Rgb(0, 0, 255));
        cx.update(|cx| {
            let theme = crate::theme::Theme::get(cx).clone();
            let images = images.read(cx);
            let green = gpui::Rgba {
                r: 0.0,
                g: 1.0,
                b: 0.0,
                a: 1.0,
            };
            assert_eq!(
                loading_fill(Art::Remote(&cover), Kind::Cover, tracker, images, cx),
                placeholder_fill(Some(green), None, &theme)
            );
            assert_eq!(
                loading_fill(Art::Remote(&other), Kind::Cover, tracker, images, cx),
                placeholder_fill(None, tracker, &theme),
                "no copy on disk yet: the tracker's colour"
            );
            assert_eq!(
                loading_fill(Art::Remote(&other), Kind::Cover, None, images, cx),
                theme.colors.placeholder
            );
        });
    }

    /// Whether the point `(x, y)` from a corner of a box rounded `r` lies
    /// inside the rounding.
    fn inside_corner(x: f32, y: f32, radius: f32) -> bool {
        x >= radius || y >= radius || (radius - x).hypot(radius - y) <= radius
    }

    /// A grid row of cover cards, as Library draws one, each card's
    /// image of a different shape.
    struct Shelf(Vec<Arc<gpui::RenderImage>>);

    impl gpui::Render for Shelf {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::{
                InteractiveElement as _, IntoElement as _, ParentElement as _, Styled as _,
            };
            let r = crate::theme::Theme::get(cx).radii.md;
            let cards: Vec<_> = self
                .0
                .iter()
                .enumerate()
                .map(|(ix, image)| {
                    super::CoverCard::new(
                        ("card", ix),
                        format!("card-{ix}"),
                        gpui::px(150.0),
                        super::image_fill(image.clone(), r.into())
                            .debug_selector(move || format!("card-{ix}-art"))
                            .into_any_element(),
                        format!("Work {ix}").into(),
                    )
                    .meta("Manga".into())
                    .render(cx)
                })
                .collect();
            gpui::div().flex().flex_col().child(
                gpui::div()
                    .h(gpui::px(260.0))
                    .pt(gpui::px(6.0))
                    .flex()
                    .gap(gpui::px(18.0))
                    .children(cards),
            )
        }
    }

    fn image(w: u32, h: u32) -> Arc<gpui::RenderImage> {
        Arc::new(crate::images::decode::from_rgba(image::RgbaImage::new(
            w, h,
        )))
    }

    #[gpui::test]
    fn every_cover_gets_the_same_box_whatever_the_images_shape(cx: &mut gpui::TestAppContext) {
        crate::ui::library::tests::init(cx);
        for (w, h) in [(2560.0, 1440.0), (880.0, 600.0)] {
            // Tall, wide, square and a cover's own shape.
            let images = vec![
                image(100, 200),
                image(300, 200),
                image(200, 200),
                image(200, 300),
            ];
            let (_, cx) = cx.add_window_view(move |_, _| Shelf(images));
            cx.simulate_resize(gpui::size(gpui::px(w), gpui::px(h)));
            cx.run_until_parked();
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            let first = cx.debug_bounds("card-0-art").expect("drawn");
            assert_eq!(first.size, gpui::size(gpui::px(150.0), gpui::px(225.0)));
            let title = |ix: usize, cx: &mut gpui::VisualTestContext| {
                cx.debug_bounds(Box::leak(
                    format!("card-{ix}-title:Work {ix}").into_boxed_str(),
                ))
                .expect("its title")
            };
            let title_y = title(0, cx).top();
            for ix in 1..4 {
                let art = cx
                    .debug_bounds(Box::leak(format!("card-{ix}-art").into_boxed_str()))
                    .expect("drawn");
                assert_eq!(art.size, first.size, "card {ix}");
                assert_eq!(art.top(), first.top(), "card {ix}");
                assert_eq!(title(ix, cx).top(), title_y, "card {ix}");
            }
        }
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
        let page = first_page(&book).unwrap();
        let cover = art::shrink(&page, Kind::Cover.target(2.0)).unwrap();
        assert_eq!(cover.dimensions(), (480, 720));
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
            (480, 720),
            "shrunk into the cover box at the default scale"
        );
    }

    #[gpui::test]
    fn a_cover_standing_in_for_a_banner_is_a_backdrop_with_the_sharp_cover(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;
        crate::ui::library::tests::init(cx);
        let png = crate::images::decode::tests::png(460, 690);
        cx.update(|cx| cx.set_global(Covers::with(Arc::new(Fixed(Ok(png))))));
        let images = cx.new(|_| ImageCache::new(64 * 1024 * 1024));
        let probe = cx.new(|_| Probe);
        let url =
            ImageUrl::parse("https://img.example.test/c/3.png", &["img.example.test"]).unwrap();
        let draw = |cx: &mut gpui::TestAppContext| {
            let shown = probe.update(cx, |_, cx| {
                banner(
                    "Kite Season",
                    None,
                    &[Art::Remote(&url)],
                    &images,
                    px(0.0),
                    cx,
                )
                .from_cover
            });
            cx.run_until_parked();
            shown
        };
        assert!(draw(cx), "the cover stands in, while it loads too");
        assert!(draw(cx));
        // Both the tiny wash and the sharp tile were loaded.
        let sizes = images.update(cx, |cache, cx| {
            [Kind::Backdrop, Kind::Cover].map(|kind| {
                let key = remote_key(&url, kind, cache);
                match cache.request(key, || unreachable!("loaded"), cx) {
                    ImageState::Ready(image) => image.size(0).width.0,
                    other => panic!("{kind:?}: {other:?}"),
                }
            })
        });
        assert_eq!(sizes, [40, 460]);

        // A real banner is not a stand-in.
        let wide =
            ImageUrl::parse("https://img.example.test/b/3.png", &["img.example.test"]).unwrap();
        let real = probe.update(cx, |_, cx| {
            banner(
                "Kite Season",
                Some(&wide),
                &[Art::Remote(&url)],
                &images,
                px(0.0),
                cx,
            )
            .from_cover
        });
        assert!(!real);

        // The wash alone, for pages that draw the cover themselves: the
        // sharp cover is not even loaded.
        let washed = cx.new(|_| ImageCache::new(64 * 1024 * 1024));
        for _ in 0..2 {
            let from_cover = probe.update(cx, |_, cx| {
                banner_wash(
                    "Kite Season",
                    None,
                    &[Art::Remote(&url)],
                    &washed,
                    px(0.0),
                    cx,
                )
                .from_cover
            });
            assert!(from_cover);
            cx.run_until_parked();
        }
        assert_eq!(
            washed.read_with(cx, |c, _| c.used_bytes()),
            40 * 60 * 4,
            "only the wash"
        );
    }

    #[test]
    fn the_tile_is_two_by_three_and_fits_the_band() {
        use gpui::size;
        let tall = super::tile_size(size(px(320.0), px(180.0)));
        assert_eq!((tall.width, tall.height), (px(96.0), px(144.0)));
        // A band narrower than the tile would be: narrowed, still 2:3.
        let narrow = super::tile_size(size(px(60.0), px(180.0)));
        assert!((narrow.height / narrow.width - 1.5).abs() < 1e-4);
        assert!(narrow.width <= px(60.0) * 0.8 + px(0.01), "{narrow:?}");
    }

    /// A band `320 x 180` whose banner is a cover standing in.
    struct Band {
        images: Entity<ImageCache>,
        url: ImageUrl,
    }

    impl gpui::Render for Band {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let art = banner(
                "Kite Season",
                None,
                &[Art::Remote(&self.url)],
                &self.images,
                px(0.0),
                cx,
            )
            .art;
            gpui::div()
                .debug_selector(|| "band".into())
                .absolute()
                .top(px(10.0))
                .left(px(20.0))
                .w(px(320.0))
                .h(px(180.0))
                .child(art)
        }
    }

    #[gpui::test]
    fn the_backdrop_tile_is_a_centred_two_by_three_cover(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        crate::ui::library::tests::init(cx);
        let png = crate::images::decode::tests::png(460, 690);
        cx.update(|cx| cx.set_global(Covers::with(Arc::new(Fixed(Ok(png))))));
        let images = cx.new(|_| ImageCache::new(64 * 1024 * 1024));
        let url =
            ImageUrl::parse("https://img.example.test/c/3.png", &["img.example.test"]).unwrap();
        let (view, cx) = cx.add_window_view(|_, _| Band { images, url });
        cx.simulate_resize(gpui::size(px(400.0), px(300.0)));
        // The wash, then the sharp cover, load over a few frames.
        for _ in 0..4 {
            cx.run_until_parked();
            view.update(cx, |_, cx| cx.notify());
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
        }
        let band = cx.debug_bounds("band").expect("the band is drawn");
        let tile = cx.debug_bounds("backdrop-tile").expect("the tile is drawn");
        let ratio = tile.size.height / tile.size.width;
        assert!((ratio - 1.5).abs() < 0.01, "2:3, not card-wide: {tile:?}");
        assert!(
            (tile.size.height - band.size.height * 0.8).abs() < px(0.5),
            "{tile:?} in {band:?}"
        );
        assert!(
            (tile.center().x - band.center().x).abs() < px(0.5),
            "centred across"
        );
        assert!(
            (tile.center().y - band.center().y).abs() < px(0.5),
            "centred down"
        );
    }

    #[gpui::test]
    fn without_a_downloader_tracker_covers_are_generated(cx: &mut gpui::TestAppContext) {
        assert!(state_with(None, cx).is_none());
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
    fn the_trackers_cover_comes_before_the_file_whenever_there_is_one() {
        let url = testing::url("list-cover/9.png");
        let file = Path::new("/library/Kite Season/01.cbz");
        assert_eq!(
            sources(Some(file), Some(&url)),
            [Art::Remote(&url), Art::File(file)],
            "linked: the tracker's cover, the file only if it fails"
        );
        assert_eq!(sources(Some(file), None), [Art::File(file)], "unlinked");
        assert_eq!(sources(None, Some(&url)), [Art::Remote(&url)]);
        assert_eq!(sources(None, None), []);
    }

    #[test]
    fn a_cover_is_the_list_entrys_then_the_file_then_generated() {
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
            [Art::Remote(&cover), Art::File(&file)],
            "the tracker's cover first, though a file is on disk"
        );
        assert_eq!(
            banner_sources(&listed),
            [Art::Remote(&banner), Art::Remote(&cover), Art::File(&file)],
            "the wide banner first, then the covers"
        );

        // A linked work whose entry is not held has only its file, unless
        // the screen read the tracker's cover itself.
        listed.entry = None;
        assert_eq!(cover_sources(&listed), [Art::File(&file)]);
        assert_eq!(banner_sources(&listed), [Art::File(&file)]);
        let read = testing::url("page-cover/5.png");
        assert_eq!(
            cover_sources_or(&listed, Some(&read)),
            [Art::Remote(&read), Art::File(&file)]
        );
    }

    /// A linked work whose entry is not in the lists shows the cover kept
    /// with its link, before its file and after a cover the screen read.
    #[test]
    fn a_linked_work_off_the_lists_keeps_the_cover_stored_with_its_link() {
        use crate::services::model::{LocalSnapshot, RemoteSnapshot};
        let kept = testing::url("kept-cover/7.png");
        let file = std::path::PathBuf::from("/library/Lantern Atlas/01.cbz");
        let mut work = crate::services::library::tests::work(1, "Lantern Atlas", 3, 1, Some(7));
        work.cover = Some(file.clone());
        work.link_cover = Some(kept.clone());
        let local = LocalSnapshot { works: vec![work] };
        let item = crate::services::library::items(
            &local,
            &RemoteSnapshot::default(),
            crate::nav::MediaKind::Manga,
        )
        .remove(0);
        assert_eq!(item.tracker_cover(), Some(&kept));
        assert_eq!(cover_sources(&item), [Art::Remote(&kept), Art::File(&file)]);
        let read = testing::url("page-cover/7.png");
        assert_eq!(
            cover_sources_or(&item, Some(&read)),
            [Art::Remote(&read), Art::File(&file)],
            "a cover read now is fresher than the kept one"
        );
    }

    #[gpui::test]
    fn a_banner_and_cover_that_fail_to_download_give_way_to_the_file(
        cx: &mut gpui::TestAppContext,
    ) {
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
                item_banner(&item, &images, px(0.0), cx);
            });
            cx.run_until_parked();
        };
        // The banner is asked for and fails, then the tracker's cover;
        // then the file is read.
        for _ in 0..4 {
            draw(cx);
        }
        assert!(recorder.asked(&testing::url("list-banner/5.png")));
        assert!(
            recorder.asked(&testing::url("list-cover/5.png")),
            "the tracker's cover comes before the file"
        );
        assert!(
            images.read_with(cx, |c, _| c.used_bytes()) > 0,
            "the file on disk is drawn"
        );
    }

    /// One card, drawn with `progress` and `status`.
    struct OneCard(Option<f32>, Option<ListStatus>);

    impl gpui::Render for OneCard {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let art = gpui::div().size_full().into_any_element();
            CoverCard::new("one", "one".into(), px(150.0), art, "A work".into())
                .progress(self.0)
                .status(self.1, MediaKind::Anime)
                .render(cx)
        }
    }

    fn bar_drawn(
        progress: Option<f32>,
        status: Option<ListStatus>,
        cx: &mut gpui::TestAppContext,
    ) -> bool {
        cx.update(|cx| {
            cx.set_global(crate::i18n::I18n::new("en"));
            cx.set_global(Theme::shelf_dark("sans-serif".into()));
        });
        let (_, cx) = cx.add_window_view(|_, _| OneCard(progress, status));
        cx.run_until_parked();
        assert!(cx.debug_bounds("one").is_some(), "the card is drawn");
        cx.debug_bounds("one-bar").is_some()
    }

    #[gpui::test]
    fn a_card_with_nothing_done_draws_no_bar(cx: &mut gpui::TestAppContext) {
        assert!(!bar_drawn(Some(0.0), None, cx));
        assert!(!bar_drawn(Some(0.0), Some(ListStatus::Current), cx));
        assert!(!bar_drawn(None, Some(ListStatus::Current), cx));
    }

    #[gpui::test]
    fn a_planned_card_draws_no_bar(cx: &mut gpui::TestAppContext) {
        assert!(!bar_drawn(Some(0.5), Some(ListStatus::Planning), cx));
    }

    #[gpui::test]
    fn a_started_card_draws_its_bar(cx: &mut gpui::TestAppContext) {
        assert!(bar_drawn(Some(8.0 / 26.0), Some(ListStatus::Current), cx));
        assert!(bar_drawn(Some(0.5), None, cx));
    }
}
