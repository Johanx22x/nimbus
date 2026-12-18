// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Design tokens: colours, spacing, radii, type sizes and the UI font, in
//! one place. Views read them from the [`Theme`] global and never write a
//! literal colour or size.
//!
//! Every token follows design direction A, "Shelf", on a dark background
//! (chosen 2026-12-17), as the approved prototype draws it.

use gpui::{App, Global, Pixels, Rgba, SharedString, px, rgb, rgba};

/// Colours by role, not by hue.
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    /// Window background.
    pub background: Rgba,
    /// Panels and cards on the background.
    pub surface: Rgba,
    /// A surface under the pointer.
    pub surface_hover: Rgba,
    /// Lines between areas.
    pub border: Rgba,
    /// Stronger lines: control outlines, dividers that must read.
    pub border_strong: Rgba,
    /// Body text.
    pub text: Rgba,
    /// Secondary text.
    pub text_muted: Rgba,
    /// Interactive accents: the selected item, links, focus.
    pub accent: Rgba,
    /// Text on the accent colour.
    pub on_accent: Rgba,
    /// Placeholder fill for images not loaded yet.
    pub placeholder: Rgba,
    /// The sidebar, a shade below the background.
    pub sidebar: Rgba,
    /// A surface raised above `surface`: the selected list, a hovered row.
    pub surface_raised: Rgba,
    /// Text between body and muted: list names, chips.
    pub text_sub: Rgba,
    /// The accent under the pointer.
    pub accent_hover: Rgba,
    /// Done: a read chapter.
    pub success: Rgba,
    /// Dark glass over artwork: badges, the back button.
    pub overlay: Rgba,
    /// Behind a dialog.
    pub backdrop: Rgba,
    /// The anime kind badge: text and fill.
    pub anime: (Rgba, Rgba),
    /// The manga kind badge: text and fill.
    pub manga: (Rgba, Rgba),
}

/// The spacing scale, small to large.
#[derive(Clone, Copy, Debug)]
pub struct Spacing {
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

/// Corner radii.
#[derive(Clone, Copy, Debug)]
pub struct Radii {
    /// Small controls.
    pub sm: Pixels,
    /// Cards and covers.
    pub md: Pixels,
    /// Large panels and dialogs.
    pub lg: Pixels,
    /// List panels and dialogs.
    pub xl: Pixels,
    /// Pills: the back button, kind badges.
    pub pill: Pixels,
}

/// Type sizes.
#[derive(Clone, Copy, Debug)]
pub struct TypeScale {
    /// Captions and metadata.
    pub small: Pixels,
    /// Body text.
    pub body: Pixels,
    /// Section titles.
    pub title: Pixels,
    /// Screen titles.
    pub headline: Pixels,
    /// A work's title on its page.
    pub display: Pixels,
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
    /// Height of a control: buttons, inputs.
    pub control: Pixels,
    /// The work page's banner.
    pub banner: Pixels,
    /// The work page's cover.
    pub detail_cover: Pixels,
}

/// UI font families to try, in order. GPUI's `.SystemUIFont` does not
/// resolve on Linux (spike S1, finding 6), so the app names a family
/// itself: the first of these that is installed. They are common on Linux
/// desktops; none is bundled.
pub const FONT_PREFERENCE: &[&str] = &[
    "Inter",
    "Noto Sans",
    "Cantarell",
    "DejaVu Sans",
    "Liberation Sans",
    "Ubuntu",
    "Roboto",
];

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
    /// Layout sizes.
    pub layout: Layout,
    /// The UI font family, resolved against the installed fonts.
    pub font_family: SharedString,
}

impl Global for Theme {}

impl Theme {
    /// Direction A, "Shelf", dark.
    #[must_use]
    pub fn shelf_dark(font_family: SharedString) -> Self {
        Self {
            colors: Colors {
                background: rgb(0x0011_1316),
                surface: rgb(0x001a_1d21),
                // Not in the design brief yet: the first border shade.
                surface_hover: rgb(0x0023_272c),
                border: rgb(0x0023_272c),
                border_strong: rgb(0x002a_2f35),
                text: rgb(0x00ec_edee),
                text_muted: rgb(0x009b_a1a6),
                accent: rgb(0x00f2_a541),
                on_accent: rgb(0x001a_1206),
                placeholder: rgb(0x0023_272c),
                sidebar: rgb(0x000f_1114),
                surface_raised: rgb(0x001e_2226),
                text_sub: rgb(0x00c9_cdd1),
                accent_hover: rgb(0x00f6_c27a),
                success: rgb(0x005b_c08a),
                overlay: rgba(0x0d0e_10d1),
                backdrop: rgba(0x0000_008c),
                anime: (rgb(0x009c_c9f5), rgb(0x0015_263a)),
                manga: (rgb(0x00f6_c27a), rgb(0x002e_2615)),
            },
            spacing: Spacing {
                xs: px(4.0),
                sm: px(8.0),
                md: px(12.0),
                lg: px(16.0),
                xl: px(24.0),
            },
            radii: Radii {
                sm: px(6.0),
                md: px(9.0),
                lg: px(10.0),
                xl: px(14.0),
                pill: px(20.0),
            },
            text: TypeScale {
                small: px(12.0),
                body: px(14.0),
                title: px(18.0),
                headline: px(30.0),
                display: px(40.0),
            },
            layout: Layout {
                sidebar: px(232.0),
                lists: px(230.0),
                card_min: px(150.0),
                grid_gap_x: px(18.0),
                grid_gap_y: px(26.0),
                control: px(44.0),
                banner: px(280.0),
                detail_cover: px(210.0),
            },
            font_family,
        }
    }

    /// The theme in use.
    #[must_use]
    pub fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }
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
mod tests {
    use super::*;

    fn installed(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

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
}
