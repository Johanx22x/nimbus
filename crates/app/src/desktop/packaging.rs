// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The desktop entry and D-Bus service file, rendered from the templates in
//! `packaging/linux/` with the names from [`domain::product`], so the
//! product name stays in one place (ADR 0003).

use std::path::Path;

use domain::product;

/// The desktop entry template.
pub const DESKTOP_TEMPLATE: &str = include_str!("../../../../packaging/linux/app.desktop.in");
/// The D-Bus session service template.
pub const SERVICE_TEMPLATE: &str = include_str!("../../../../packaging/linux/app.service.in");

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
