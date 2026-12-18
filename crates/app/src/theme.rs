// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Design tokens: colours, spacing, radii, type sizes and the UI font, in
//! one place. Views read them from the [`Theme`] global and never write a
//! literal colour or size.
//!
//! Colours and the font follow design direction A, "Shelf", on a dark
//! background (chosen 2026-12-17). Spacing, radii and type sizes are still
//! placeholders until the mock-ups fix them; views need no change when
//! they do.

use gpui::{App, Global, Pixels, Rgba, SharedString, px, rgb};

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
                // Not in the brief yet: the page colour on the accent.
                on_accent: rgb(0x0011_1316),
                placeholder: rgb(0x0023_272c),
            },
            spacing: Spacing {
                xs: px(4.0),
                sm: px(8.0),
                md: px(12.0),
                lg: px(16.0),
                xl: px(24.0),
            },
            radii: Radii {
                sm: px(4.0),
                md: px(6.0),
                lg: px(10.0),
            },
            text: TypeScale {
                small: px(12.0),
                body: px(14.0),
                title: px(18.0),
                headline: px(24.0),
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
