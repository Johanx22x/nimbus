// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Interface icons: the vendored SVG files in `crates/app/assets/icons/`
//! (see `docs/third-party.md`), built into the binary and served to GPUI
//! through [`Assets`], with the product's own mark ([`LOGO`]) from
//! `crates/app/assets/brand/`.
//!
//! Every icon is a 24 × 24 stroke drawing. GPUI paints an SVG as an alpha
//! mask tinted with the element's text colour, so an icon takes the colour
//! of the text around it unless it is given its own with `text_color`.

use std::borrow::Cow;

use gpui::{SharedString, Styled, Svg, px, svg};

/// An icon the app draws. Each one is one file under `icons/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    /// Home.
    Home,
    /// The library.
    Library,
    /// Discover: a compass, so it does not read as Search.
    Discover,
    /// Search.
    Search,
    /// The schedule.
    Schedule,
    /// Feeds (a later milestone).
    Feeds,
    /// Downloads.
    Download,
    /// Settings.
    Settings,
    /// Sync now, try again.
    Refresh,
    /// Pause.
    Pause,
    /// Play, resume.
    Play,
    /// Done, up to date.
    Check,
    /// No connection.
    Offline,
    /// Something needs a look.
    Alert,
    /// Close.
    Close,
    /// Expand upwards, collapse.
    ChevronUp,
    /// Expand downwards.
    ChevronDown,
    /// Sign in.
    SignIn,
    /// Back, turn towards the left.
    ChevronLeft,
    /// Turn towards the right.
    ChevronRight,
    /// Dock beside the app.
    Dock,
    /// Shrink to a corner.
    Mini,
    /// Back to the full view.
    Maximize,
    /// Collapse the sidebar to its rail.
    SidebarCollapse,
    /// Expand the sidebar from its rail.
    SidebarExpand,
    /// A place in a ranking.
    Star,
    /// A countdown.
    Clock,
    /// Picked out, in a checklist.
    Minus,
    /// More filters.
    Filters,
    /// A note.
    Info,
    /// A favourite.
    Heart,
    /// Edit.
    Pencil,
    /// Hidden from view.
    EyeOff,
    /// Undo.
    Undo,
    /// One more, add.
    Plus,
    /// Delete.
    Trash,
    /// Private.
    Lock,
    /// Liked.
    Smile,
    /// Neutral.
    Meh,
    /// Disliked.
    Frown,
    /// Stop playing.
    Stop,
    /// The episode before.
    Previous,
    /// The episode after.
    Next,
    /// The subtitle track.
    Subtitles,
    /// The audio track.
    Audio,
    /// More actions.
    More,
    /// Something is on its way.
    Loading,
    /// The sound, to mute.
    Volume,
    /// Muted.
    Muted,
    /// Out of fullscreen.
    Minimize,
}

impl Icon {
    /// Every icon, for the asset table and its tests.
    pub const ALL: [Self; 50] = [
        Self::Home,
        Self::Library,
        Self::Discover,
        Self::Search,
        Self::Schedule,
        Self::Feeds,
        Self::Download,
        Self::Settings,
        Self::Refresh,
        Self::Pause,
        Self::Play,
        Self::Check,
        Self::Offline,
        Self::Alert,
        Self::Close,
        Self::ChevronUp,
        Self::ChevronDown,
        Self::SignIn,
        Self::ChevronLeft,
        Self::ChevronRight,
        Self::Dock,
        Self::Mini,
        Self::Maximize,
        Self::SidebarCollapse,
        Self::SidebarExpand,
        Self::Star,
        Self::Clock,
        Self::Minus,
        Self::Filters,
        Self::Info,
        Self::Heart,
        Self::Pencil,
        Self::EyeOff,
        Self::Undo,
        Self::Plus,
        Self::Trash,
        Self::Lock,
        Self::Smile,
        Self::Meh,
        Self::Frown,
        Self::Stop,
        Self::Previous,
        Self::Next,
        Self::Subtitles,
        Self::Audio,
        Self::More,
        Self::Loading,
        Self::Volume,
        Self::Muted,
        Self::Minimize,
    ];

    /// The asset path GPUI loads it from.
    #[must_use]
    pub const fn path(self) -> &'static str {
        match self {
            Self::Home => "icons/house.svg",
            Self::Library => "icons/library-big.svg",
            Self::Discover => "icons/compass.svg",
            Self::Search => "icons/search.svg",
            Self::Schedule => "icons/calendar.svg",
            Self::Feeds => "icons/rss.svg",
            Self::Download => "icons/download.svg",
            Self::Settings => "icons/settings.svg",
            Self::Refresh => "icons/refresh-cw.svg",
            Self::Pause => "icons/pause.svg",
            Self::Play => "icons/play.svg",
            Self::Check => "icons/check.svg",
            Self::Offline => "icons/wifi-off.svg",
            Self::Alert => "icons/circle-alert.svg",
            Self::Close => "icons/x.svg",
            Self::ChevronUp => "icons/chevron-up.svg",
            Self::ChevronDown => "icons/chevron-down.svg",
            Self::SignIn => "icons/log-in.svg",
            Self::ChevronLeft => "icons/chevron-left.svg",
            Self::ChevronRight => "icons/chevron-right.svg",
            Self::Dock => "icons/panel-right.svg",
            Self::Mini => "icons/picture-in-picture-2.svg",
            Self::Maximize => "icons/maximize.svg",
            Self::SidebarCollapse => "icons/panel-left-close.svg",
            Self::SidebarExpand => "icons/panel-left-open.svg",
            Self::Star => "icons/star.svg",
            Self::Clock => "icons/clock.svg",
            Self::Minus => "icons/minus.svg",
            Self::Filters => "icons/sliders-horizontal.svg",
            Self::Info => "icons/info.svg",
            Self::Heart => "icons/heart.svg",
            Self::Pencil => "icons/pencil.svg",
            Self::EyeOff => "icons/eye-off.svg",
            Self::Undo => "icons/undo-2.svg",
            Self::Plus => "icons/plus.svg",
            Self::Trash => "icons/trash-2.svg",
            Self::Lock => "icons/lock.svg",
            Self::Smile => "icons/smile.svg",
            Self::Meh => "icons/meh.svg",
            Self::Frown => "icons/frown.svg",
            Self::Stop => "icons/square.svg",
            Self::Previous => "icons/skip-back.svg",
            Self::Next => "icons/skip-forward.svg",
            Self::Subtitles => "icons/captions.svg",
            Self::Audio => "icons/audio-lines.svg",
            Self::More => "icons/ellipsis.svg",
            Self::Loading => "icons/loader-circle.svg",
            Self::Volume => "icons/volume-2.svg",
            Self::Muted => "icons/volume-x.svg",
            Self::Minimize => "icons/minimize.svg",
        }
    }

    /// The file's bytes, built into the binary.
    #[must_use]
    pub const fn bytes(self) -> &'static [u8] {
        macro_rules! file {
            ($name:literal) => {
                include_bytes!(concat!("../../assets/icons/", $name, ".svg"))
            };
        }
        match self {
            Self::Home => file!("house"),
            Self::Library => file!("library-big"),
            Self::Discover => file!("compass"),
            Self::Search => file!("search"),
            Self::Schedule => file!("calendar"),
            Self::Feeds => file!("rss"),
            Self::Download => file!("download"),
            Self::Settings => file!("settings"),
            Self::Refresh => file!("refresh-cw"),
            Self::Pause => file!("pause"),
            Self::Play => file!("play"),
            Self::Check => file!("check"),
            Self::Offline => file!("wifi-off"),
            Self::Alert => file!("circle-alert"),
            Self::Close => file!("x"),
            Self::ChevronUp => file!("chevron-up"),
            Self::ChevronDown => file!("chevron-down"),
            Self::SignIn => file!("log-in"),
            Self::ChevronLeft => file!("chevron-left"),
            Self::ChevronRight => file!("chevron-right"),
            Self::Dock => file!("panel-right"),
            Self::Mini => file!("picture-in-picture-2"),
            Self::Maximize => file!("maximize"),
            Self::SidebarCollapse => file!("panel-left-close"),
            Self::SidebarExpand => file!("panel-left-open"),
            Self::Star => file!("star"),
            Self::Clock => file!("clock"),
            Self::Minus => file!("minus"),
            Self::Filters => file!("sliders-horizontal"),
            Self::Info => file!("info"),
            Self::Heart => file!("heart"),
            Self::Pencil => file!("pencil"),
            Self::EyeOff => file!("eye-off"),
            Self::Undo => file!("undo-2"),
            Self::Plus => file!("plus"),
            Self::Trash => file!("trash-2"),
            Self::Lock => file!("lock"),
            Self::Smile => file!("smile"),
            Self::Meh => file!("meh"),
            Self::Frown => file!("frown"),
            Self::Stop => file!("square"),
            Self::Previous => file!("skip-back"),
            Self::Next => file!("skip-forward"),
            Self::Subtitles => file!("captions"),
            Self::Audio => file!("audio-lines"),
            Self::More => file!("ellipsis"),
            Self::Loading => file!("loader-circle"),
            Self::Volume => file!("volume-2"),
            Self::Muted => file!("volume-x"),
            Self::Minimize => file!("minimize"),
        }
    }
}

/// `icon` at `size` pixels square, tinted with `color`.
#[must_use]
pub fn icon(icon: Icon, size: f32, color: impl Into<gpui::Hsla>) -> Svg {
    // GPUI paints an svg with its own text colour, which it does not
    // inherit from the parent: without one the icon is not drawn at all.
    svg()
        .path(icon.path())
        .size(px(size))
        .flex_none()
        .text_color(color)
}

/// Where GPUI loads the product's mark from: the Open halo, an open ring
/// around a bright core. It is the monochrome file of the three in
/// `crates/app/assets/brand/`, since GPUI paints an svg as a mask in the
/// element's text colour anyway; [`logo`] gives it the accent.
pub const LOGO: &str = "brand/nimbus-symbolic.svg";

/// The bytes of [`LOGO`], built into the binary.
const LOGO_BYTES: &[u8] = include_bytes!("../../assets/brand/nimbus-symbolic.svg");

/// The product's mark at `size` pixels square, tinted with `color`.
#[must_use]
pub fn logo(size: f32, color: impl Into<gpui::Hsla>) -> Svg {
    svg()
        .path(LOGO)
        .size(px(size))
        .flex_none()
        .text_color(color)
}

/// A square icon button, `size` pixels a side, with `label` as its
/// tooltip and as its name for a screen reader: the prototype's `.ib`,
/// no fill until hovered. Add `on_click`.
pub fn icon_button(
    id: impl Into<gpui::ElementId>,
    glyph: Icon,
    label: SharedString,
    size: f32,
    cx: &gpui::App,
) -> gpui::Stateful<gpui::Div> {
    use gpui::{InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _};
    let theme = crate::theme::Theme::get(cx);
    let c = theme.colors;
    let el = gpui::div()
        .id(id.into())
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.radii.lg)
        .cursor_pointer()
        .hover(move |s| s.bg(c.surface_raised))
        .active(move |s| s.bg(c.border_strong))
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .tooltip(super::activity::tooltip(label));
    super::focusable(el, theme).child(icon(glyph, (size * 0.45).round().max(15.0), c.text))
}

/// The app's built-in assets: the icons and the logo. Hand it to
/// `Application::with_assets`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Assets;

impl gpui::AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path == LOGO {
            return Ok(Some(Cow::Borrowed(LOGO_BYTES)));
        }
        Ok(Icon::ALL
            .iter()
            .find(|i| i.path() == path)
            .map(|i| Cow::Borrowed(i.bytes())))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Icon::ALL
            .iter()
            .map(|i| i.path())
            .chain([LOGO])
            .filter(|p| p.starts_with(path))
            .map(SharedString::from)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use gpui::AssetSource as _;

    use super::*;

    #[test]
    fn every_icon_loads_as_a_stroke_drawing_of_the_set() {
        for i in Icon::ALL {
            let bytes = Assets.load(i.path()).unwrap().expect("built in");
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(text.contains("viewBox=\"0 0 24 24\""), "{i:?}");
            assert!(text.contains("stroke=\"currentColor\""), "{i:?}");
        }
        let paths: std::collections::BTreeSet<_> = Icon::ALL.iter().map(|i| i.path()).collect();
        assert_eq!(paths.len(), Icon::ALL.len(), "one file per icon");
    }

    #[test]
    fn each_icon_path_and_bytes_name_the_same_file() {
        for i in Icon::ALL {
            let name = i
                .path()
                .strip_prefix("icons/")
                .and_then(|p| p.strip_suffix(".svg"))
                .expect("icons/<name>.svg");
            let text = std::str::from_utf8(i.bytes()).unwrap();
            assert!(
                text.contains(&format!("class=\"lucide lucide-{name}\"")),
                "{i:?}: {} holds another icon",
                i.path()
            );
        }
    }

    #[test]
    fn unknown_paths_are_not_found_and_the_folder_lists_every_icon() {
        assert!(Assets.load("icons/none.svg").unwrap().is_none());
        assert_eq!(Assets.list("icons/").unwrap().len(), Icon::ALL.len());
    }

    #[test]
    fn the_logo_is_served_and_listed() {
        let bytes = Assets.load(LOGO).unwrap().expect("built in");
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.contains("viewBox=\"0 0 64 64\""));
        assert!(text.contains("currentColor"), "a mask GPUI can tint");
        assert_eq!(
            Assets.list("brand/").unwrap(),
            vec![SharedString::from(LOGO)]
        );
    }

    #[test]
    fn every_vendored_file_has_an_icon() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/icons");
        let on_disk = std::fs::read_dir(dir).unwrap().count();
        assert_eq!(on_disk, Icon::ALL.len(), "an icon file is not drawn");
    }
}
