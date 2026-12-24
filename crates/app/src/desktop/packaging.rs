// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The desktop entry and D-Bus service file, rendered from the templates in
//! `packaging/linux/` with the names from [`domain::product`], so the
//! product name stays in one place (ADR 0003), and the list of the app
//! icons in `assets/app-icon/`.
//!
//! The icons are files in the hicolor layout, named after the app id,
//! rather than rendered at packaging time: that would need an SVG
//! rasteriser on every packager's machine, and checked-in PNGs can be
//! looked at in review. A test renders the SVG and compares, so a PNG that
//! no longer matches it fails. They sit in the top-level `assets/`, the
//! only place the content policy lets binary files in
//! (`scripts/content-policy.sh`).
//!
//! The window sets no icon of its own. GPUI 0.3 takes one only on X11
//! (`WindowOptions::icon`); on Wayland the compositor and the shell find
//! it through the window's app id, which the shell sets to
//! [`product::APP_ID`], the name of the desktop entry and of the icons.
//! Setting the X11 icon too was left out: it would decode a PNG at every
//! start for the fallback session only, and X11 shells also find the icon
//! through `StartupWMClass`, which is the app id as well.

use std::path::Path;

use domain::product;

/// The desktop entry template.
pub const DESKTOP_TEMPLATE: &str = include_str!("../../../../packaging/linux/app.desktop.in");
/// The D-Bus session service template.
pub const SERVICE_TEMPLATE: &str = include_str!("../../../../packaging/linux/app.service.in");

/// The pixel sizes of the app icon's PNGs, each in `hicolor/<n>x<n>/apps/`.
pub const ICON_SIZES: [u32; 7] = [16, 32, 48, 64, 128, 256, 512];

/// The app icon's files, relative to `assets/app-icon/` and to
/// `$datadir/icons/` where they are installed: a PNG per [`ICON_SIZES`],
/// the scalable SVG and the symbolic one. The desktop entry's `Icon=` is
/// the app id, so these names must be too.
#[must_use]
pub fn icon_files() -> Vec<String> {
    let id = product::APP_ID;
    ICON_SIZES
        .iter()
        .map(|n| format!("hicolor/{n}x{n}/apps/{id}.png"))
        .chain([
            format!("hicolor/scalable/apps/{id}.svg"),
            format!("hicolor/symbolic/apps/{id}-symbolic.svg"),
        ])
        .collect()
}

/// A rendered file and the name it must be installed under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    /// File name, such as `<app id>.desktop`.
    pub file_name: String,
    /// The file's contents.
    pub contents: String,
}

/// A placeholder the renderer does not know.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownPlaceholder(pub String);

impl std::fmt::Display for UnknownPlaceholder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unknown placeholder @{}@ in a template", self.0)
    }
}

impl std::error::Error for UnknownPlaceholder {}

/// Fills `@NAME@`, `@BINARY@`, `@APP_ID@`, `@URI_SCHEME@` and `@BINDIR@`.
///
/// # Errors
///
/// Fails on any other `@WORD@`, so a typo in a template cannot ship.
pub fn render(template: &str, bindir: &Path) -> Result<String, UnknownPlaceholder> {
    let bindir = bindir.display().to_string();
    let values = [
        ("NAME", product::NAME),
        ("BINARY", product::BINARY),
        ("APP_ID", product::APP_ID),
        ("URI_SCHEME", product::URI_SCHEME),
        ("BINDIR", bindir.as_str()),
    ];
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('@') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let word_len = after
            .find(|c: char| !(c.is_ascii_uppercase() || c == '_'))
            .unwrap_or(after.len());
        if word_len > 0 && after[word_len..].starts_with('@') {
            let word = &after[..word_len];
            let value = values
                .iter()
                .find(|(key, _)| *key == word)
                .map(|(_, value)| *value)
                .ok_or_else(|| UnknownPlaceholder(word.to_owned()))?;
            out.push_str(value);
            rest = &after[word_len + 1..];
        } else {
            out.push('@');
            rest = after;
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// Both files, for a binary installed in `bindir`.
///
/// # Errors
///
/// Fails if a template has an unknown placeholder.
pub fn render_all(bindir: &Path) -> Result<[Rendered; 2], UnknownPlaceholder> {
    Ok([
        Rendered {
            file_name: format!("{}.desktop", product::APP_ID),
            contents: render(DESKTOP_TEMPLATE, bindir)?,
        },
        Rendered {
            file_name: format!("{}.service", product::APP_ID),
            contents: render(SERVICE_TEMPLATE, bindir)?,
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(contents: &str, key: &str) -> Option<String> {
        contents
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .map(str::to_owned)
    }

    #[test]
    fn the_desktop_entry_registers_the_scheme_and_dbus_activation() {
        let [desktop, service] = render_all(Path::new("/usr/bin")).unwrap();
        assert_eq!(desktop.file_name, format!("{}.desktop", product::APP_ID));
        let d = &desktop.contents;
        assert_eq!(entry(d, "Name").as_deref(), Some(product::NAME));
        assert_eq!(
            entry(d, "MimeType"),
            Some(format!("x-scheme-handler/{};", product::URI_SCHEME))
        );
        assert_eq!(entry(d, "DBusActivatable").as_deref(), Some("true"));
        assert_eq!(entry(d, "Exec"), Some(format!("{} %U", product::BINARY)));
        assert_eq!(entry(d, "Icon").as_deref(), Some(product::APP_ID));
        assert!(!d.contains('@'), "unrendered placeholder:\n{d}");

        // DBusActivatable requires the desktop file to be named after the
        // bus name, and a service file with that name.
        assert_eq!(service.file_name, format!("{}.service", product::APP_ID));
        let s = &service.contents;
        assert_eq!(entry(s, "Name").as_deref(), Some(product::APP_ID));
        assert_eq!(
            entry(s, "Exec"),
            Some(format!(
                "/usr/bin/{} --gapplication-service",
                product::BINARY
            ))
        );
    }

    fn icons_dir() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/app-icon")
    }

    fn brand(name: &str) -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/brand")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// Every file under `dir`, relative to it, with `/` between parts.
    fn tree(dir: &Path, base: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                tree(&path, base, out);
            } else {
                let rel = path.strip_prefix(base).unwrap();
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }

    #[test]
    fn the_icon_tree_holds_exactly_the_app_icons_named_after_the_app_id() {
        let mut on_disk = Vec::new();
        tree(&icons_dir(), &icons_dir(), &mut on_disk);
        on_disk.sort();
        let mut expected = icon_files();
        expected.sort();
        assert_eq!(on_disk, expected, "a stale or missing icon");
    }

    #[test]
    fn the_installed_svgs_are_the_brand_files() {
        let id = product::APP_ID;
        let read = |rel: String| std::fs::read(icons_dir().join(rel)).unwrap();
        assert!(read(format!("hicolor/scalable/apps/{id}.svg")) == brand("nimbus.svg"));
        assert!(
            read(format!("hicolor/symbolic/apps/{id}-symbolic.svg"))
                == brand("nimbus-symbolic.svg")
        );
    }

    fn rasterise(svg: &[u8], size: u32) -> resvg::tiny_skia::Pixmap {
        let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default()).unwrap();
        let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size).unwrap();
        let scale = f32::from(u16::try_from(size).unwrap()) / tree.size().width();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::from_scale(scale, scale),
            &mut pixmap.as_mut(),
        );
        pixmap
    }

    #[test]
    fn every_brand_svg_parses_as_the_halo_on_a_64_unit_square() {
        for name in ["nimbus.svg", "nimbus-symbolic.svg", "nimbus-mark.svg"] {
            let svg = brand(name);
            let tree = resvg::usvg::Tree::from_data(&svg, &resvg::usvg::Options::default())
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(tree.size().width(), 64.0, "{name}");
            assert_eq!(tree.size().height(), 64.0, "{name}");
            let text = std::str::from_utf8(&svg).unwrap();
            assert!(
                text.contains("M32 12A20 20 0 1 1 14.7 42"),
                "{name}: the ring"
            );
            assert!(
                text.contains("<circle cx=\"32\" cy=\"32\" r=\"7\""),
                "{name}: the core"
            );
            for metadata in ["inkscape", "sodipodi", "<metadata", "data-name"] {
                assert!(!text.contains(metadata), "{name}: editor metadata");
            }
        }
        let symbolic = String::from_utf8(brand("nimbus-symbolic.svg")).unwrap();
        assert!(
            !symbolic.contains('#'),
            "the symbolic icon has no colour of its own"
        );
        let mark = String::from_utf8(brand("nimbus-mark.svg")).unwrap();
        assert!(
            mark.contains("#4FB3EC") && !mark.contains("<rect"),
            "the accent mark, no tile"
        );
    }

    #[test]
    fn every_png_is_its_size_and_matches_the_svg() {
        let svg = brand("nimbus.svg");
        let id = product::APP_ID;
        for n in ICON_SIZES {
            let path = icons_dir().join(format!("hicolor/{n}x{n}/apps/{id}.png"));
            let png = image::open(&path).unwrap().to_rgba8();
            assert_eq!(png.dimensions(), (n, n), "{}", path.display());
            let want = rasterise(&svg, n);
            // Two rasterisers disagree a little on antialiased edges; a
            // stale PNG differs across whole shapes.
            let mut total = 0u64;
            for (i, px) in png.pixels().enumerate() {
                let w = want.pixels()[i].demultiply();
                let w = [w.red(), w.green(), w.blue(), w.alpha()];
                total +=
                    px.0.iter()
                        .zip(w)
                        .map(|(a, b)| u64::from(a.abs_diff(b)))
                        .sum::<u64>();
            }
            // At most 2 levels in 255 per channel on average.
            let channels = u64::from(n * n * 4);
            assert!(
                total < 2 * channels,
                "{n}x{n} differs from nimbus.svg: {total} over {channels} channels"
            );
        }
    }

    /// The Windows icon (`assets/windows/nimbus.ico`, built into the
    /// executable) holds the checked-in PNGs up to 256 px, unchanged, so
    /// it shows the same logo.
    #[test]
    fn the_windows_icon_is_the_png_icons() {
        let ico = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/windows/nimbus.ico"),
        )
        .unwrap();
        let u16_at = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]);
        let u32_at = |at: usize| u32::from_le_bytes(ico[at..at + 4].try_into().unwrap());
        let sizes: Vec<u32> = ICON_SIZES.into_iter().filter(|n| *n <= 256).collect();
        assert_eq!((u16_at(0), u16_at(2)), (0, 1), "an icon file");
        assert_eq!(usize::from(u16_at(4)), sizes.len());
        let mut end = 6 + 16 * sizes.len();
        for (i, n) in sizes.iter().enumerate() {
            let entry = 6 + 16 * i;
            // 0 stands for 256.
            let side = u32::from(ico[entry]);
            assert_eq!(if side == 0 { 256 } else { side }, *n);
            assert_eq!(u32::from(ico[entry + 1]), side);
            let (len, at) = (u32_at(entry + 8) as usize, u32_at(entry + 12) as usize);
            let png = std::fs::read(
                icons_dir().join(format!("hicolor/{n}x{n}/apps/{}.png", product::APP_ID)),
            )
            .unwrap();
            assert_eq!(&ico[at..at + len], png.as_slice(), "{n}x{n}");
            end = end.max(at + len);
        }
        assert_eq!(end, ico.len(), "nothing else in it");
    }

    #[test]
    fn unknown_placeholders_are_refused_and_lone_at_signs_kept() {
        assert_eq!(
            render("a @NOPE@ b", Path::new("/x")),
            Err(UnknownPlaceholder("NOPE".into()))
        );
        assert_eq!(
            render("mail@ x @ @@", Path::new("/x")).unwrap(),
            "mail@ x @ @@"
        );
        assert_eq!(
            render("@BINDIR@/x", Path::new("/opt/b")).unwrap(),
            "/opt/b/x"
        );
    }
}
