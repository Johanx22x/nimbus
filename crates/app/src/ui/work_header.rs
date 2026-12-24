// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The top of a work's page, shared by the local work page and the
//! tracker's: the banner with the back button on it, and the cover beside
//! the title and its details. Both pages lay it out here, so they cannot
//! drift apart.
//!
//! The banner runs edge to edge of the screen, square, from its top; the
//! rest sits in the centred page box, as the prototype's `.wtop`: the
//! back button over the banner at the box's left edge, the cover rising
//! 150 px into the banner, and the details taking what is left beside
//! it, at least 420 px; with less room they wrap under the cover, which
//! shrinks to 140 px.

use gpui::{
    AnyElement, App, ClickEvent, Corners, Div, ElementId, InteractiveElement, IntoElement,
    ParentElement, Pixels, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div,
    linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px,
};

use super::{
    art_frame::ArtFrame,
    focusable,
    icons::{Icon, icon},
    layout::{ContentBox, page_row},
};
use crate::{i18n::Translate as _, theme::Theme};

/// The least the details get beside the cover (`.info{flex:1 1 420px}`).
pub const INFO_BASIS: f32 = 420.0;
/// Space between the cover and the details.
pub const COVER_GAP: f32 = 30.0;
/// The cover's width in a narrow page box.
pub const NARROW_COVER: f32 = 140.0;
/// Below this page-box width the cover shrinks to [`NARROW_COVER`].
pub const NARROW_BELOW: f32 = 760.0;
/// How far the cover rises into the banner.
pub const COVER_RISE: f32 = 150.0;
/// Space above the details beside the cover: they start low on the
/// banner, where its shade is dark enough to read on.
pub const INFO_TOP: f32 = 70.0;
/// Widest the details column gets: its lines and rules stop where the
/// text does instead of running to the page's edge.
pub const INFO_MAX: f32 = 880.0;

/// How the header is laid out in a page box of a given width.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Header {
    /// The cover's width; its height is 1.5 times that.
    pub cover: Pixels,
    /// Whether the details go under the cover instead of beside it.
    pub stacked: bool,
    /// The title's size.
    pub title: Pixels,
}

impl Header {
    /// The header for a page box `width` wide.
    #[must_use]
    pub fn at(width: Pixels, theme: &Theme) -> Self {
        let narrow = width < px(NARROW_BELOW);
        let cover = if narrow {
            px(NARROW_COVER)
        } else {
            theme.layout.detail_cover
        };
        Self {
            cover,
            stacked: width < cover + px(COVER_GAP + INFO_BASIS),
            title: if narrow {
                theme.text.headline
            } else {
                theme.text.display
            },
        }
    }

    /// The details column's width in a page box `width` wide: beside the
    /// cover, what the cover leaves; under it, the box; at most
    /// [`INFO_MAX`] either way.
    #[must_use]
    pub fn info_width(self, width: Pixels) -> Pixels {
        let room = if self.stacked {
            width
        } else {
            width - self.cover - px(COVER_GAP)
        };
        room.min(px(INFO_MAX)).max(px(0.0))
    }
}

/// The back button: a 36 px glass button with a chevron and `short`
/// ("Library"), `full` ("Library · Watching") in its tooltip.
pub fn back_button(
    id: impl Into<ElementId>,
    short: SharedString,
    full: &str,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("place", full.to_owned());
    let tip = cx.t_args("work-back-tooltip", &args);
    let el = div()
        .id(id.into())
        .debug_selector(|| "work-back".into())
        .group("work-back")
        .h(px(36.0))
        .pl(px(10.0))
        .pr(px(14.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.0))
        .rounded(theme.radii.lg)
        .border_1()
        .border_color(c.glass_border)
        .bg(c.glass)
        .shadow(theme.shadows.control.clone())
        .text_size(theme.text.caption)
        .font_weight(theme.weights.semibold)
        .text_color(c.text)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |s| s.bg(c.glass_hover).border_color(c.glass_border_hover))
        .tooltip(super::activity::tooltip(tip))
        .on_click(on_click);
    focusable(el, theme)
        .child(
            div()
                .flex_none()
                .group_hover("work-back", |s| s.ml(px(-2.0)).mr(px(2.0)))
                .child(icon(Icon::ChevronLeft, 16.0, c.text)),
        )
        .child(short)
}

/// The short form of a back label: the screen, without the list
/// ("Library · Watching" is "Library").
#[must_use]
pub fn short_label(full: &SharedString) -> SharedString {
    match full.split_once(" · ") {
        Some((short, _)) => SharedString::from(short.to_owned()),
        None => full.clone(),
    }
}

/// The corners of the banner's art: none. The band runs edge to edge of
/// the screen, so it is square.
#[must_use]
pub fn banner_corners() -> Corners<Pixels> {
    Corners::default()
}

/// The banner band: `art` across the whole screen, edge to edge and from
/// its top, covering the band and shaded into the background at its
/// foot, with `back` over it at the left edge of the page box `cb`. Draw
/// `art` with [`banner_corners`].
pub fn banner_band(art: AnyElement, back: impl IntoElement, cb: ContentBox, cx: &App) -> Div {
    let theme = Theme::get(cx);
    let c = theme.colors;
    let scrim = div().bg(linear_gradient(
        180.0,
        linear_color_stop(c.banner_shade, 0.0),
        linear_color_stop(c.background, 1.0),
    ));
    let frame = ArtFrame::new(banner_corners())
        .selector("work-banner")
        .art(art)
        .layer("scrim", scrim);
    div()
        .debug_selector(|| "work-banner".into())
        .relative()
        .w_full()
        .h(theme.layout.banner)
        .flex_none()
        .overflow_hidden()
        .bg(c.placeholder)
        .child(frame.render().absolute().inset_0())
        .child(
            page_row(cb, div().flex().child(back))
                .absolute()
                .left_0()
                .top(theme.layout.page_top),
        )
}

/// The cover and the details beside it (or under it), risen into the
/// banner above.
pub fn top(header: Header, cover: AnyElement, info: impl IntoElement, cx: &App) -> Div {
    let theme = Theme::get(cx);
    let cover = div()
        .debug_selector(|| "work-cover".into())
        .w(header.cover)
        .h(header.cover * 1.5)
        .flex_none()
        .rounded(theme.radii.md)
        .shadow(theme.shadows.hero.clone())
        .child(cover);
    let info = div()
        .debug_selector(|| "work-info".into())
        .min_w_0()
        .max_w(px(INFO_MAX))
        .flex()
        .flex_col()
        .gap(theme.spacing.md)
        .when(header.stacked, gpui::Styled::w_full)
        .when(!header.stacked, |d| d.flex_1().pt(px(INFO_TOP)))
        .child(info);
    div()
        .debug_selector(|| "work-top".into())
        .w_full()
        .mt(px(-COVER_RISE))
        .flex()
        .when(header.stacked, |d| d.flex_col().gap(theme.spacing.xl))
        .when(!header.stacked, |d| d.gap(px(COVER_GAP)))
        .child(cover)
        .child(info)
}

/// The details' first line: the kind badge and the muted counts.
pub fn kind_line(kind: impl IntoElement, meta: SharedString, cx: &App) -> Div {
    let theme = Theme::get(cx);
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme.spacing.sm)
        .child(kind)
        .child(super::muted(meta, cx))
}

/// A work's title, `size` big, in the display cut.
pub fn title(text: SharedString, size: Pixels, cx: &App) -> Div {
    let theme = Theme::get(cx);
    div()
        .font_family(theme.display_family.clone())
        .text_size(size)
        .font_weight(theme.weights.heavy)
        .line_height(gpui::relative(theme.line.tight))
        .text_color(theme.colors.text)
        .child(text)
}

/// A bar of the loading skeleton, `w` wide and `h` tall.
pub fn skeleton_bar(w: Pixels, h: Pixels, cx: &App) -> Div {
    let theme = Theme::get(cx);
    div()
        .w(w)
        .max_w_full()
        .h(h)
        .flex_none()
        .rounded(theme.radii.sm)
        .bg(theme.colors.surface)
}

/// A page section's heading, as the prototype's `.sec h2`: 18 px, 800.
pub fn section_heading(text: SharedString, cx: &App) -> Div {
    let theme = Theme::get(cx);
    div()
        .text_size(px(18.0))
        .font_weight(theme.weights.heavy)
        .line_height(gpui::relative(theme.line.tight))
        .text_color(theme.colors.text)
        .child(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme() -> Theme {
        Theme::shelf_dark("sans-serif".into())
    }

    #[test]
    fn the_details_sit_beside_the_cover_while_they_get_420_px() {
        let t = theme();
        let wide = Header::at(px(1500.0), &t);
        assert_eq!(wide.cover, px(210.0));
        assert!(!wide.stacked);
        // 210 + 30 + 420 = 660.
        let mid = Header::at(px(770.0), &t);
        assert!(!mid.stacked && mid.cover == px(210.0));
        // The cover shrinks first: 140 + 30 + 420 = 590.
        let small = Header::at(px(600.0), &t);
        assert_eq!(small.cover, px(140.0));
        assert!(!small.stacked);
        assert!(small.title < wide.title);
        assert!(Header::at(px(589.0), &t).stacked);
        assert!(Header::at(px(200.0), &t).stacked);
    }

    #[test]
    fn the_short_label_drops_the_list() {
        assert_eq!(short_label(&"Library · Watching".into()), "Library");
        assert_eq!(short_label(&"Home".into()), "Home");
    }
}
