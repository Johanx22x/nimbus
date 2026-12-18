// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The product's identity. This is the only place the name is written in
//! code, so a rename starts here (see docs/adr/0003-product-name-is-a-parameter.md).

/// Display name, as shown in the UI and window titles.
pub const NAME: &str = "Teno";

/// Executable name and the folder name under the XDG base directories.
pub const BINARY: &str = "teno";

/// Reverse-DNS application id: desktop file, D-Bus and Wayland `app_id`.
pub const APP_ID: &str = "io.github.johanx22x.Teno";

/// URI scheme the OS hands back to the app, e.g. for the tracker login redirect.
pub const URI_SCHEME: &str = "teno";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_is_the_lowercase_name() {
        assert_eq!(BINARY, NAME.to_lowercase());
    }

    #[test]
    fn app_id_ends_with_the_name() {
        let last = APP_ID.rsplit('.').next().unwrap();
        assert_eq!(last, NAME);
        assert!(
            APP_ID.split('.').count() >= 3,
            "app id needs at least three segments"
        );
    }

    #[test]
    fn uri_scheme_is_valid_and_matches_the_binary() {
        // RFC 3986: ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )
        let mut chars = URI_SCHEME.chars();
        assert!(chars.next().is_some_and(|c| c.is_ascii_lowercase()));
        assert!(chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "+-.".contains(c)));
        assert_eq!(URI_SCHEME, BINARY);
    }
}
