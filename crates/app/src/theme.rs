// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Design tokens: colours, spacing, radii, type, shadows and motion, in
//! one place. Views read them from the [`Theme`] global and never write a
//! literal colour or size.
//!
//! Every token follows design direction A, "Shelf", on a dark background
//! (chosen 2026-12-17), as the approved prototype draws it. Where a value
//! has no counterpart in the prototype (the list status colours, the
//! second shadow layer) its doc says why it exists.

use std::time::Duration;

use gpui::{App, BoxShadow, FontWeight, Global, Pixels, Rgba, SharedString, point, px, rgb, rgba};
use tracker::ListStatus;

/// Colours by role, not by hue.
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    /// Window background (`--bg`).
    pub background: Rgba,
    /// Panels, cards and controls on the background (`--s2`).
    pub surface: Rgba,
    /// A surface raised above `surface`, and every hover fill (`--s3`).
    pub surface_raised: Rgba,
    /// A surface between the background and `surface`: the cards inside
    /// the activity popover, the busy activity chip.
    pub surface_low: Rgba,
    /// Lines between areas (`--line`).
    pub border: Rgba,
    /// Control outlines and the selected chip or segment (`--line2`).
    pub border_strong: Rgba,
    /// Body text (`--ink`).
    pub text: Rgba,
    /// Secondary text (`--mut`).
    pub text_muted: Rgba,
    /// Text between body and muted: list names, chips (`--sub`).
    pub text_sub: Rgba,
    /// Interactive accents: the selected item, links, the focus ring
    /// (`--acc`).
    pub accent: Rgba,
    /// The accent under the pointer (`--acc2`).
    pub accent_hover: Rgba,
    /// Text on the accent colour (`--on`).
    pub on_accent: Rgba,
    /// A deeper shade of the accent, for decoration only (never under
    /// text): the colour of the logo on light grounds, such as print or a
    /// white page, where the accent itself is too pale. The app's own
    /// dark grounds draw the logo in [`Self::accent`], so no view uses
    /// it today; it stays so the brand colours live in one place.
    pub accent_deep: Rgba,
    /// Done: a read chapter (`--ok`).
    pub success: Rgba,
    /// Fill of an image that has not loaded yet.
    pub placeholder: Rgba,
    /// The sidebar, a shade below the background.
    pub sidebar: Rgba,
    /// Dark glass over artwork: rank and score chips, the back button.
    pub overlay: Rgba,
    /// Denser glass, for text that must read over any artwork: the list
    /// status badge and the quick-add button.
    pub overlay_strong: Rgba,
    /// The track under a progress bar on a cover.
    pub progress_track: Rgba,
    /// Something went wrong: an error's text and mark. The dropped list
    /// status's colour, so the app has one red.
    pub error: Rgba,
    /// The outline of a control in the error state.
    pub error_border: Rgba,
    /// The fill of a control in the error state.
    pub error_fill: Rgba,
    /// Waiting on something outside the app: the text and mark of the
    /// offline state. Amber, so it never reads as the accent.
    pub warning: Rgba,
    /// The outline of a control that says the app is offline; its text
    /// is `warning`.
    pub offline_border: Rgba,
    /// The fill of a control that says the app is offline.
    pub offline_fill: Rgba,
    /// A download's progress.
    pub download: Rgba,
    /// Behind a dialog.
    pub backdrop: Rgba,
    /// Glass over a banner: the back button's fill (the prototype's
    /// `.backb`, a little denser as GPUI has no backdrop blur).
    pub glass: Rgba,
    /// [`Colors::glass`] under the pointer.
    pub glass_hover: Rgba,
    /// The outline of a glass button.
    pub glass_border: Rgba,
    /// [`Colors::glass_border`] under the pointer.
    pub glass_border_hover: Rgba,
    /// The top of the shade over a work page's banner; it fades down to
    /// the background.
    pub banner_shade: Rgba,
    /// The ring of a chapter or episode not started yet.
    pub unread_ring: Rgba,
    /// Behind the reader's pages, in every presentation (`.layer`).
    pub reader: Rgba,
    /// The anime kind badge: text and fill.
    pub anime: (Rgba, Rgba),
    /// The manga kind badge: text and fill.
    pub manga: (Rgba, Rgba),
    /// The schedule's Finale tag: its fill and the text on it.
    pub finale: (Rgba, Rgba),
    /// One colour per list status.
    pub status: StatusColors,
}

/// The colour of each list status. The prototype has none; these are the
/// project's own, spread round the hue wheel away from the brand blue,
/// set apart from it by lightness where the hue is close, and light
/// enough to read on dark glass (tests check the contrast and the
/// lightness gap).
/// A status is never shown by colour alone: its label goes with it.
#[derive(Clone, Copy, Debug)]
pub struct StatusColors {
    /// Watching or reading now.
    pub current: Rgba,
    /// Planned.
    pub planning: Rgba,
    /// Finished.
    pub completed: Rgba,
    /// On hold.
    pub paused: Rgba,
    /// Given up.
    pub dropped: Rgba,
    /// Watching or reading again.
    pub repeating: Rgba,
}

impl StatusColors {
    /// Every status, in the order the library lists them.
    pub const ALL: [ListStatus; 6] = [
        ListStatus::Current,
        ListStatus::Planning,
        ListStatus::Completed,
        ListStatus::Paused,
        ListStatus::Dropped,
        ListStatus::Repeating,
    ];

    /// The colour of `status`.
    #[must_use]
    pub const fn of(&self, status: ListStatus) -> Rgba {
        match status {
            ListStatus::Current => self.current,
            ListStatus::Planning => self.planning,
            ListStatus::Completed => self.completed,
            ListStatus::Paused => self.paused,
            ListStatus::Dropped => self.dropped,
            ListStatus::Repeating => self.repeating,
        }
    }
}

/// The spacing scale, small to large.
#[derive(Clone, Copy, Debug)]
pub struct Spacing {
    /// Hairline gaps: between segments, under a title.
    pub xxs: Pixels,
    /// Extra small.
    pub xs: Pixels,
    /// Small.
    pub sm: Pixels,
    /// Medium.
    pub md: Pixels,
    /// Large.
    pub lg: Pixels,
    /// Extra large.
    pub xl: Pixels,
}

/// Corner radii, by what they round.
#[derive(Clone, Copy, Debug)]
pub struct Radii {
    /// Kind badges and small thumbnails.
    pub sm: Pixels,
    /// Chips, list rows, menu rows' container gaps.
    pub chip: Pixels,
    /// Covers and nav rows.
    pub md: Pixels,
    /// Buttons, inputs, selects and the segmented control.
    pub lg: Pixels,
    /// Wide cards, schedule slots, menus.
    pub card: Pixels,
    /// List panels and the mini player.
    pub xl: Pixels,
    /// Dialogs and the palette.
    pub dialog: Pixels,
    /// Pills: badges over art, the back button.
    pub pill: Pixels,
}

/// Type sizes, by role.
#[derive(Clone, Copy, Debug)]
pub struct TypeScale {
    /// Badges, kind tags, key hints.
    pub micro: Pixels,
    /// Metadata under a card.
    pub small: Pixels,
    /// Chips, segments, subtitles, links.
    pub caption: Pixels,
    /// Buttons, card titles, list rows.
    pub body: Pixels,
    /// Running text: the window's base size.
    pub base: Pixels,
    /// Section titles.
    pub title: Pixels,
    /// Screen titles.
    pub headline: Pixels,
    /// A work's title on its page.
    pub display: Pixels,
    /// The spotlight's title on Home.
    pub hero: Pixels,
}

/// Font weights, by role. Only weights a static font has are used: the
/// Inter found on Linux is usually the static collection, where the
/// prototype's in-between 550 and 650 snap to a neighbour chosen by the
/// font matcher, not by the design. Card titles take 500, which keeps two
/// lines of 14 px text light, and section titles and the primary button
/// 700, a step above the 600 of segments and the selected nav row.
#[derive(Clone, Copy, Debug)]
pub struct Weights {
    /// Running text.
    pub regular: FontWeight,
    /// Card titles.
    pub medium: FontWeight,
    /// Segments, the selected nav row.
    pub semibold: FontWeight,
    /// Section titles and the primary button.
    pub strong: FontWeight,
    /// Badges.
    pub bold: FontWeight,
    /// Screen titles.
    pub heavy: FontWeight,
}

/// Line heights as a multiple of the font size. GPUI's default is the
/// golden ratio, which makes every text box taller than the design, so
/// the shared text helpers always set one of these.
#[derive(Clone, Copy, Debug)]
pub struct LineHeights {
    /// Running text.
    pub base: f32,
    /// Two-line card titles.
    pub card: f32,
    /// Controls: one line, centred in a fixed height.
    pub control: f32,
    /// Screen and section titles.
    pub tight: f32,
    /// The spotlight's title.
    pub hero: f32,
}

/// Shadows. Each one has two layers: a tight contact shadow that keeps the
/// edge crisp on the dark background, and the prototype's soft one.
#[derive(Clone, Debug)]
pub struct Shadows {
    /// A cover card under the pointer.
    pub lift: Vec<BoxShadow>,
    /// Menus and popovers.
    pub popover: Vec<BoxShadow>,
    /// Dialogs and the palette.
    pub dialog: Vec<BoxShadow>,
    /// The cover on a work page and the mini player.
    pub hero: Vec<BoxShadow>,
    /// A glass control over artwork: the back button.
    pub control: Vec<BoxShadow>,
}

/// Durations of the motion in the prototype. GPUI has no transitions;
/// these feed `with_animation`, and are skipped under reduced motion.
#[derive(Clone, Copy, Debug)]
pub struct Motion {
    /// Hover and selection changes (`--t`).
    pub fast: Duration,
    /// Menus opening.
    pub pop: Duration,
    /// An image fading in once loaded.
    pub image_in: Duration,
}

/// Fixed sizes of the layout, from the design.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    /// Sidebar width.
    pub sidebar: Pixels,
    /// The library's list column.
    pub lists: Pixels,
    /// Narrowest a cover card gets in the grid.
    pub card_min: Pixels,
    /// Gap between grid columns.
    pub grid_gap_x: Pixels,
    /// Gap between grid rows.
    pub grid_gap_y: Pixels,
    /// Height of a control: buttons, inputs, selects.
    pub control: Pixels,
    /// Height of a chip and of a segment.
    pub chip: Pixels,
    /// Height of a row in a menu.
    pub menu_row: Pixels,
    /// The work page's banner.
    pub banner: Pixels,
    /// The work page's cover.
    pub detail_cover: Pixels,
    /// Widest the content of a screen gets; wider windows centre it.
    pub page_max: Pixels,
    /// Side padding of a screen at its narrowest and widest.
    pub page_pad: (Pixels, Pixels),
    /// Side padding of a screen as a share of the window width, between
    /// the two bounds of `page_pad`.
    pub page_pad_share: f32,
    /// Space above a screen's first row.
    pub page_top: Pixels,
    /// Space under a screen's last row.
    pub page_bottom: Pixels,
    /// Space between sections of a screen.
    pub section_gap: Pixels,
}

/// UI font families to try, in order. GPUI's `.SystemUIFont` does not
/// resolve on Linux (spike S1, finding 6), so the app names a family
/// itself: the first of these that is installed. They are common on Linux
/// desktops; none is bundled.
#[cfg(not(windows))]
pub const FONT_PREFERENCE: &[&str] = &[
    "Inter",
    "Noto Sans",
    "Cantarell",
    "DejaVu Sans",
    "Liberation Sans",
    "Ubuntu",
    "Roboto",
];

/// UI font families to try, in order, on Windows, which has none of the
/// Linux ones: Windows 11's UI font, then Windows 10's. DirectWrite falls
/// back from them for scripts they lack.
#[cfg(windows)]
pub const FONT_PREFERENCE: &[&str] = &["Segoe UI Variable Text", "Segoe UI"];

/// The monospace family, for code and the like: the generic name where
/// fontconfig resolves it, Windows's own elsewhere (DirectWrite knows no
/// generic names).
#[cfg(not(windows))]
pub const MONOSPACE: &str = "monospace";
/// The monospace family on Windows.
#[cfg(windows)]
pub const MONOSPACE: &str = "Consolas";

/// The cut of the UI font for large titles, if installed. The prototype
/// tightens its headings by 2% of the size; GPUI has no letter spacing,
/// and Inter's display cut is drawn with that tighter spacing.
///
/// The fallback order for titles: "Inter Display" when the UI font is
/// Inter and the display cut is installed too (the static collection
/// ships both); else the UI font itself, Inter or whichever family of
/// [`FONT_PREFERENCE`] was found first, at the same weights.
pub const DISPLAY_FAMILY: (&str, &str) = ("Inter", "Inter Display");

/// The design tokens.
#[derive(Clone, Debug)]
pub struct Theme {
    /// Colours.
    pub colors: Colors,
    /// Spacing scale.
    pub spacing: Spacing,
    /// Corner radii.
    pub radii: Radii,
    /// Type sizes.
    pub text: TypeScale,
    /// Font weights.
    pub weights: Weights,
    /// Line heights.
    pub line: LineHeights,
    /// Shadows.
    pub shadows: Shadows,
    /// Motion.
    pub motion: Motion,
    /// Layout sizes.
    pub layout: Layout,
    /// The UI font family, resolved against the installed fonts.
    pub font_family: SharedString,
    /// The family for screen titles and larger: the display cut of the UI
    /// font when it is installed, else the UI font.
    pub display_family: SharedString,
}

impl Global for Theme {}

/// A shadow layer of black at `alpha`.
fn layer(y: f32, blur: f32, alpha: f32) -> BoxShadow {
    BoxShadow {
        color: gpui::hsla(0.0, 0.0, 0.0, alpha),
        offset: point(px(0.0), px(y)),
        blur_radius: px(blur),
        spread_radius: px(0.0),
        inset: false,
    }
}

impl Theme {
    /// Direction A, "Shelf", dark, in `font_family` for every size.
    #[must_use]
    #[allow(clippy::too_many_lines)] // One literal per token, in one place.
    pub fn shelf_dark(font_family: SharedString) -> Self {
        Self {
            colors: Colors {
                background: rgb(0x0011_1316),
                surface: rgb(0x001a_1d21),
                surface_raised: rgb(0x001e_2226),
                surface_low: rgb(0x0016_191c),
                border: rgb(0x0023_272c),
                border_strong: rgb(0x002a_2f35),
                text: rgb(0x00ec_edee),
                text_muted: rgb(0x009b_a1a6),
                text_sub: rgb(0x00c9_cdd1),
                // "Deep Sky", the project's own blue (ADR 0036).
                accent: rgb(0x004f_b3ec),
                accent_hover: rgb(0x0086_cbf3),
                on_accent: rgb(0x000b_1620),
                accent_deep: rgb(0x002b_8fd6),
                success: rgb(0x005b_c08a),
                // The prototype's loading fill: darker than any surface, so
                // an image arriving brightens the slot instead of flashing.
                placeholder: rgb(0x0018_1b1f),
                sidebar: rgb(0x000f_1114),
                overlay: rgba(0x0d0e_10d1),
                overlay_strong: rgba(0x0d0e_10e0),
                progress_track: rgba(0x0000_0073),
                // The activity design's: a dim red and a dim amber, each a
                // tint of its text colour over the sidebar.
                warning: rgb(0x00f6_c27a),
                error: rgb(0x00f2_7c86),
                error_border: rgb(0x0047_262a),
                error_fill: rgb(0x0021_1517),
                offline_border: rgb(0x003a_3020),
                offline_fill: rgb(0x001d_1912),
                download: rgb(0x00cd_e7fa),
                backdrop: rgba(0x0000_008c),
                glass: rgba(0x1011_14b8),
                glass_hover: rgba(0x1011_14d1),
                glass_border: rgba(0xffff_ff24),
                glass_border_hover: rgba(0xffff_ff3d),
                banner_shade: rgba(0x1113_1633),
                reader: rgb(0x000b_0c0e),
                unread_ring: rgb(0x0055_5c63),
                // An ice blue, lighter than the accent so the two never
                // read as one colour (a test checks the gap).
                anime: (rgb(0x00cd_e7fa), rgb(0x0015_263a)),
                manga: (rgb(0x00f6_c27a), rgb(0x002e_2615)),
                finale: (rgb(0x00c9_a0f0), rgb(0x001d_1226)),
                status: StatusColors {
                    current: rgb(0x0062_d296),
                    planning: rgb(0x00c2_cbff),
                    completed: rgb(0x00c9_b3fa),
                    paused: rgb(0x00e2_d45e),
                    dropped: rgb(0x00f2_7c86),
                    repeating: rgb(0x004f_d1c5),
                },
            },
            spacing: Spacing {
                xxs: px(2.0),
                xs: px(4.0),
                sm: px(8.0),
                md: px(12.0),
                lg: px(16.0),
                xl: px(24.0),
            },
            radii: Radii {
                sm: px(6.0),
                chip: px(8.0),
                md: px(9.0),
                lg: px(10.0),
                card: px(12.0),
                xl: px(14.0),
                dialog: px(16.0),
                pill: px(999.0),
            },
            text: TypeScale {
                micro: px(11.0),
                small: px(12.0),
                caption: px(13.0),
                body: px(14.0),
                base: px(15.0),
                title: px(17.0),
                headline: px(30.0),
                display: px(40.0),
                hero: px(46.0),
            },
            weights: Weights {
                regular: FontWeight::NORMAL,
                medium: FontWeight::MEDIUM,
                semibold: FontWeight::SEMIBOLD,
                strong: FontWeight::BOLD,
                bold: FontWeight::BOLD,
                heavy: FontWeight::EXTRA_BOLD,
            },
            line: LineHeights {
                base: 1.5,
                card: 1.35,
                control: 1.25,
                tight: 1.1,
                hero: 1.03,
            },
            shadows: Shadows {
                lift: vec![layer(2.0, 4.0, 0.3), layer(14.0, 30.0, 0.45)],
                popover: vec![layer(2.0, 6.0, 0.35), layer(16.0, 40.0, 0.6)],
                dialog: vec![layer(4.0, 12.0, 0.35), layer(30.0, 80.0, 0.6)],
                hero: vec![layer(4.0, 10.0, 0.35), layer(20.0, 50.0, 0.55)],
                control: vec![layer(4.0, 16.0, 0.28)],
            },
            motion: Motion {
                fast: Duration::from_millis(180),
                pop: Duration::from_millis(200),
                image_in: Duration::from_millis(420),
            },
            layout: Layout {
                sidebar: px(232.0),
                lists: px(230.0),
                card_min: px(150.0),
                grid_gap_x: px(18.0),
                grid_gap_y: px(26.0),
                control: px(44.0),
                chip: px(34.0),
                menu_row: px(38.0),
                banner: px(280.0),
                detail_cover: px(210.0),
                page_max: px(1500.0),
                page_pad: (px(16.0), px(40.0)),
                page_pad_share: 0.03,
                page_top: px(26.0),
                page_bottom: px(60.0),
                section_gap: px(34.0),
            },
            display_family: font_family.clone(),
            font_family,
        }
    }

    /// The theme for the fonts installed here: the UI font from
    /// [`FONT_PREFERENCE`], and its display cut for titles when there is one.
    #[must_use]
    pub fn for_installed(installed: &[String]) -> Self {
        let font = pick_font(FONT_PREFERENCE, installed);
        let mut theme = Self::shelf_dark(font.clone());
        let (base, display) = DISPLAY_FAMILY;
        if font == base && installed.iter().any(|f| f == display) {
            theme.display_family = SharedString::from(display);
        }
        theme
    }

    /// The theme in use.
    #[must_use]
    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }
}

/// Cubic bezier easing through (0,0), (x1,y1), (x2,y2), (1,1), as CSS
/// `cubic-bezier()`: `t` is the share of the time gone, the result the
/// share of the way gone.
#[must_use]
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let curve = |a: f32, b: f32, s: f32| {
        let u = 1.0 - s;
        3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
    };
    // Solve x(s) = t by bisection: x is monotonic for x1, x2 in [0, 1].
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..24 {
        let mid = f32::midpoint(lo, hi);
        if curve(x1, x2, mid) < t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    curve(y1, y2, f32::midpoint(lo, hi))
}

/// The prototype's standard easing, `cubic-bezier(.2,.7,.2,1)`.
#[must_use]
pub fn ease_out(t: f32) -> f32 {
    cubic_bezier(0.2, 0.7, 0.2, 1.0, t)
}

/// The prototype's springy easing, `cubic-bezier(.22,1.25,.36,1)`: it
/// overshoots a little before it settles.
#[must_use]
pub fn spring(t: f32) -> f32 {
    cubic_bezier(0.22, 1.25, 0.36, 1.0, t)
}

/// The WCAG 2 contrast ratio of two opaque colours, 1 to 21.
#[must_use]
pub fn contrast(a: Rgba, b: Rgba) -> f32 {
    fn channel(c: f32) -> f32 {
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    let luminance = |c: Rgba| 0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b);
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// `top` drawn over the opaque `bottom` at `top`'s alpha.
#[must_use]
pub fn over(top: Rgba, bottom: Rgba) -> Rgba {
    let mix = |t: f32, b: f32| t * top.a + b * (1.0 - top.a);
    Rgba {
        r: mix(top.r, bottom.r),
        g: mix(top.g, bottom.g),
        b: mix(top.b, bottom.b),
        a: 1.0,
    }
}

/// The fill of a status badge drawn on `surface` rather than on art: the
/// status colour at 14% over the surface.
#[must_use]
pub fn solid_badge_fill(color: Rgba, surface: Rgba) -> Rgba {
    over(with_alpha(color, 0.14), surface)
}

/// `color` at `alpha`.
#[must_use]
pub fn with_alpha(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

/// The first family in `preference` that is installed. If none is, the
/// first preference: GPUI then logs a warning and uses its own fallback,
/// which is better than guessing from the installed list (it holds symbol
/// and icon fonts too).
#[must_use]
pub fn pick_font(preference: &[&str], installed: &[String]) -> SharedString {
    preference
        .iter()
        .find(|want| installed.iter().any(|have| have == *want))
        .or(preference.first())
        .map_or_else(
            || SharedString::from("sans-serif"),
            |f| SharedString::from(*f),
        )
}

#[cfg(test)]
/// CIE L*, 0 (black) to 100 (white), of an opaque colour.
pub(crate) fn lightness(c: Rgba) -> f32 {
    let y = {
        let channel = |v: f32| {
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
    };
    if y > 216.0 / 24389.0 {
        116.0 * y.cbrt() - 16.0
    } else {
        y * 24389.0 / 27.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn every_weight_is_one_a_static_font_has() {
        let w = Theme::shelf_dark("Inter".into()).weights;
        for weight in [w.regular, w.medium, w.semibold, w.strong, w.bold, w.heavy] {
            assert!(weight.0 % 100.0 == 0.0, "{weight:?} would snap");
        }
        assert!(w.medium.0 < w.semibold.0 && w.semibold.0 < w.strong.0);
    }

    // The display cut belongs to the Linux preference's first family.
    #[cfg(not(windows))]
    #[test]
    fn the_display_cut_is_used_only_with_its_family() {
        let both = installed(&["Inter", "Inter Display"]);
        assert_eq!(Theme::for_installed(&both).display_family, "Inter Display");
        let plain = installed(&["Inter"]);
        assert_eq!(Theme::for_installed(&plain).display_family, "Inter");
        let other = installed(&["Noto Sans", "Inter Display"]);
        assert_eq!(Theme::for_installed(&other).display_family, "Noto Sans");
    }

    #[test]
    fn every_status_colour_reads_on_its_badges() {
        let theme = Theme::shelf_dark("sans-serif".into());
        let c = theme.colors;
        // The glass badge sits on artwork: check it over the darkest and
        // the lightest art. The solid one sits on a surface.
        let over_black = over(c.overlay_strong, rgb(0x0000_0000));
        let over_white = over(c.overlay_strong, rgb(0x00ff_ffff));
        for status in StatusColors::ALL {
            let fg = c.status.of(status);
            for bg in [
                over_black,
                over_white,
                solid_badge_fill(fg, c.surface),
                c.background,
            ] {
                let ratio = contrast(fg, bg);
                assert!(ratio >= 4.5, "{status:?} on {bg:?}: {ratio:.2}");
            }
        }
    }

    #[test]
    fn the_accent_pairs_read() {
        let c = Theme::shelf_dark("sans-serif".into()).colors;
        let pairs = [
            ("on_accent on accent", c.on_accent, c.accent),
            ("on_accent on accent_hover", c.on_accent, c.accent_hover),
            ("anime on its fill", c.anime.0, c.anime.1),
            ("manga on its fill", c.manga.0, c.manga.1),
            ("download on background", c.download, c.background),
            ("download on surface", c.download, c.surface),
            ("warning on offline_fill", c.warning, c.offline_fill),
            ("accent on background", c.accent, c.background),
            ("accent on surface", c.accent, c.surface),
        ];
        for (what, fg, bg) in pairs {
            let ratio = contrast(fg, bg);
            assert!(ratio >= 4.5, "{what}: {ratio:.2}");
        }
    }

    #[test]
    fn the_blues_are_set_apart_from_the_accent_by_lightness() {
        let c = Theme::shelf_dark("sans-serif".into()).colors;
        for (what, other) in [
            ("anime", c.anime.0),
            ("download", c.download),
            ("planning", c.status.planning),
        ] {
            for (name, accent) in [("accent", c.accent), ("accent_hover", c.accent_hover)] {
                let gap = (lightness(other) - lightness(accent)).abs();
                let need = if name == "accent" { 7.0 } else { 3.5 };
                assert!(gap >= need, "{what} vs {name}: ΔL* {gap:.1}");
            }
        }
        // Offline keeps its amber; it must not turn into the accent.
        assert!(c.warning != c.accent && c.warning != c.accent_hover);
    }

    #[test]
    fn the_lightness_formula_matches_known_values() {
        assert!(lightness(rgb(0x0000_0000)).abs() < 0.01);
        assert!((lightness(rgb(0x00ff_ffff)) - 100.0).abs() < 0.01);
        // Middle grey #777 is L* 50.0.
        assert!((lightness(rgb(0x0077_7777)) - 50.03).abs() < 0.1);
    }

    #[test]
    fn the_contrast_formula_matches_known_pairs() {
        let black = rgb(0x0000_0000);
        let white = rgb(0x00ff_ffff);
        assert!((contrast(black, white) - 21.0).abs() < 0.01);
        assert!((contrast(white, white) - 1.0).abs() < 0.001);
        // #777 on white is the textbook 4.48:1.
        assert!((contrast(rgb(0x0077_7777), white) - 4.48).abs() < 0.01);
    }

    #[test]
    fn the_easings_start_and_end_in_place() {
        for ease in [ease_out, spring] {
            assert!(ease(0.0).abs() < 1e-3);
            assert!((ease(1.0) - 1.0).abs() < 1e-3);
        }
        assert!(
            ease_out(0.5) > 0.5,
            "an ease out is past halfway at half time"
        );
        let peak = (0..=100_u8)
            .map(|i| spring(f32::from(i) / 100.0))
            .fold(0.0, f32::max);
        assert!(peak > 1.0, "the spring overshoots: {peak}");
    }

    #[cfg(not(windows))]
    #[test]
    fn the_first_installed_preference_wins() {
        let fonts = installed(&["Zeta", "DejaVu Sans", "Noto Sans"]);
        assert_eq!(pick_font(FONT_PREFERENCE, &fonts), "Noto Sans");
    }

    #[test]
    fn without_a_preferred_font_the_first_preference_is_named() {
        let fonts = installed(&["Zeta Symbols"]);
        assert_eq!(pick_font(FONT_PREFERENCE, &fonts), FONT_PREFERENCE[0]);
        assert_eq!(pick_font(&[], &fonts), "sans-serif");
    }

    #[cfg(windows)]
    #[test]
    fn windows_uses_its_own_ui_font() {
        let fonts = installed(&["Arial", "Segoe UI", "Segoe UI Variable Text"]);
        assert_eq!(pick_font(FONT_PREFERENCE, &fonts), "Segoe UI Variable Text");
        let older = installed(&["Arial", "Segoe UI"]);
        assert_eq!(pick_font(FONT_PREFERENCE, &older), "Segoe UI");
    }
}
