// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The product's identity. This is the only place the name is written in
//! code, so a rename starts here (see docs/adr/0003-product-name-is-a-parameter.md).

/// Display name, as shown in the UI and window titles.
pub const NAME: &str = "Nimbus";

/// Executable name and the folder name under the XDG base directories.
pub const BINARY: &str = "nimbus";

/// Reverse-DNS application id: desktop file, D-Bus and Wayland `app_id`.
pub const APP_ID: &str = "io.github.johanx22x.Nimbus";

/// URI scheme the OS hands back to the app, e.g. for the tracker login redirect.
pub const URI_SCHEME: &str = "nimbus";

/// The name the product had before (ADR 0036). Only the migration of
/// existing data, and the message that asks to close the former app,
/// use it.
pub const FORMER_NAME: &str = "Teno";

/// The former [`BINARY`]: the folder name of existing data.
pub const FORMER_BINARY: &str = "teno";

/// The former [`APP_ID`]: the attribute of existing keyring items.
pub const FORMER_APP_ID: &str = "io.github.johanx22x.Teno";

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
    fn the_former_name_follows_the_same_rules() {
        assert_eq!(FORMER_BINARY, FORMER_NAME.to_lowercase());
        assert_eq!(FORMER_APP_ID.rsplit('.').next(), Some(FORMER_NAME));
        // Only the last segment changed: the same owner and prefix.
        assert_eq!(
            FORMER_APP_ID.rsplit_once('.').map(|(p, _)| p),
            APP_ID.rsplit_once('.').map(|(p, _)| p)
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
