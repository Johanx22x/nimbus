// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Rules for file and folder names inside a torrent.
//!
//! A torrent's names are chosen by whoever made it. They are refused,
//! never repaired, when they could escape a folder, mean something else on
//! another file system, hide text, or break a terminal: a repaired name
//! could collide with another one, and a torrent with a bad name is not
//! worth the guess. Even an accepted name is used only inside the engine's
//! own folder for that torrent; Teno builds its library paths from its
//! own names (ADR 0020).

use std::fmt;

/// Longest component accepted, in bytes: the common file-system limit.
pub const MAX_COMPONENT_BYTES: usize = 255;

/// Why a name is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    /// Empty.
    Empty,
    /// `.` or `..`.
    Dots,
    /// Longer than [`MAX_COMPONENT_BYTES`].
    TooLong,
    /// Not valid UTF-8.
    NotUtf8,
    /// A path separator (`/` or `\`) inside a component.
    Separator,
    /// NUL, another control character, or an invisible formatting
    /// character (bidi controls, zero-width characters).
    Control,
    /// A character Windows file systems refuse: `<>:"|?*`.
    Reserved,
    /// A name Windows reserves for devices (`CON`, `NUL`, `COM1`, ...),
    /// with or without an extension.
    DeviceName,
    /// Ends in a dot or a space, which Windows drops.
    TrailingDotOrSpace,
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "an empty name",
            Self::Dots => "a '.' or '..' name",
            Self::TooLong => "a name longer than 255 bytes",
            Self::NotUtf8 => "a name that is not valid UTF-8",
            Self::Separator => "a path separator inside a name",
            Self::Control => "a control or invisible character in a name",
            Self::Reserved => "a character file systems reserve in a name",
            Self::DeviceName => "a reserved device name",
            Self::TrailingDotOrSpace => "a name ending in a dot or a space",
        })
    }
}

/// Checks one path component and returns it as text.
///
/// # Errors
///
/// The first rule the name breaks.
pub fn check_component(raw: &[u8]) -> Result<&str, NameError> {
    if raw.is_empty() {
        return Err(NameError::Empty);
    }
    if raw.len() > MAX_COMPONENT_BYTES {
        return Err(NameError::TooLong);
    }
    let name = std::str::from_utf8(raw).map_err(|_| NameError::NotUtf8)?;
    if name == "." || name == ".." {
        return Err(NameError::Dots);
    }
    for c in name.chars() {
        if c == '/' || c == '\\' {
            return Err(NameError::Separator);
        }
        if is_invisible(c) {
            return Err(NameError::Control);
        }
        if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
            return Err(NameError::Reserved);
        }
    }
    if name.ends_with(['.', ' ']) {
        return Err(NameError::TrailingDotOrSpace);
    }
    if is_device_name(name) {
        return Err(NameError::DeviceName);
    }
    Ok(name)
}

/// Control characters (C0, DEL, C1), bidi controls, zero-width and other
/// invisible formatting characters, and line or paragraph separators.
pub(crate) fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{061c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}'
        )
}

/// `CON`, `PRN`, `AUX`, `NUL`, `COM0`–`COM9`, `LPT0`–`LPT9` (also with
/// superscript digits), case-insensitive, alone or before an extension.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        _ => {
            let mut chars = upper.chars();
            let prefix: String = chars.by_ref().take(3).collect();
            let rest: Vec<char> = chars.collect();
            (prefix == "COM" || prefix == "LPT")
                && rest.len() == 1
                && (rest[0].is_ascii_digit() || matches!(rest[0], '¹' | '²' | '³'))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_names_pass() {
        for name in [
            "Sample Title v01.cbz",
            "a",
            "...hidden",
            ".config",
            "紙の灯籠 第1巻.epub",
            "COM10.txt",
            "CONSOLE.txt",
            "Group A - Sample Title (2021)",
        ] {
            assert_eq!(check_component(name.as_bytes()), Ok(name));
        }
        let longest = "a".repeat(MAX_COMPONENT_BYTES);
        assert!(check_component(longest.as_bytes()).is_ok());
    }

    #[test]
    fn hostile_names_are_refused() {
        use NameError::*;
        let cases: &[(&[u8], NameError)] = &[
            (b"", Empty),
            (b".", Dots),
            (b"..", Dots),
            (b"../evil.cbz", Separator),
            (b"/etc/passwd", Separator),
            (b"..\\evil.cbz", Separator),
            (b"C:\\evil", Reserved),
            (b"a\0b.cbz", Control),
            (b"a\nb", Control),
            (b"a\x1b[31mb", Control),
            (b"a\x7fb", Control),
            ("a\u{0085}b".as_bytes(), Control),
            ("evil\u{202e}zbc.exe".as_bytes(), Control),
            ("a\u{200b}b".as_bytes(), Control),
            (b"\xff\xfe", NotUtf8),
            (b"a\xc0\xafb", NotUtf8),
            (b"what?", Reserved),
            (b"a*b", Reserved),
            (b"a|b", Reserved),
            (b"name.", TrailingDotOrSpace),
            (b"name ", TrailingDotOrSpace),
            (b"CON", DeviceName),
            (b"con.cbz", DeviceName),
            (b"Nul.tar.gz", DeviceName),
            (b"COM1", DeviceName),
            (b"lpt9.txt", DeviceName),
            ("COM\u{00b9}".as_bytes(), DeviceName),
            (b"AUX .txt", DeviceName),
        ];
        for (raw, expected) in cases {
            assert_eq!(check_component(raw), Err(*expected), "{raw:?}");
        }
        let long = "a".repeat(MAX_COMPONENT_BYTES + 1);
        assert_eq!(check_component(long.as_bytes()), Err(TooLong));
    }
}
