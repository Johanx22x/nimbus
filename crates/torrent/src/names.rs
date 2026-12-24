// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Rules for file and folder names inside a torrent.
//!
//! A torrent's names are chosen by whoever made it. They are refused,
//! never repaired, when they could escape a folder, mean something else on
//! another file system, hide text, or break a terminal: a repaired name
//! could collide with another one, and a torrent with a bad name is not
//! worth the guess. Even an accepted name is used only inside the engine's
//! own folder for that torrent; Nimbus builds its library paths from its
//! own names (ADR 0020).

use std::fmt;

use domain::text::is_hidden;
use icu_normalizer::ComposingNormalizerBorrowed;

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
    /// NUL, another control character, or a character that hides or
    /// reorders text ([`domain::text::is_hidden`]: bidi controls,
    /// zero-width characters, Hangul fillers, tag characters, variation
    /// selectors).
    Control,
    /// A character that looks like a path separator or a run of dots
    /// (`∕`, `／`, `⁄`, `․`, `‥`), or one that normalises to a separator,
    /// or a name that normalises to `.` or `..`.
    LookAlike,
    /// Starts with a space, which most tools hide.
    LeadingSpace,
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
            Self::LookAlike => "a character that looks like a path separator or dots in a name",
            Self::LeadingSpace => "a name starting with a space",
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
        if is_hidden(c) {
            return Err(NameError::Control);
        }
        if is_look_alike(c) {
            return Err(NameError::LookAlike);
        }
        if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
            return Err(NameError::Reserved);
        }
    }
    if name.starts_with(' ') {
        return Err(NameError::LeadingSpace);
    }
    if name.ends_with(['.', ' ']) {
        return Err(NameError::TrailingDotOrSpace);
    }
    if !name.is_ascii() {
        // Tools that normalise names (NFKC) must not turn this one into a
        // path: `．．` becomes `..`, `／` becomes `/`.
        let normal = NFKC.normalize(name);
        if normal == "." || normal == ".." {
            return Err(NameError::LookAlike);
        }
        if normal.contains(['/', '\\']) {
            return Err(NameError::LookAlike);
        }
    }
    if is_device_name(name) {
        return Err(NameError::DeviceName);
    }
    Ok(name)
}

const NFKC: ComposingNormalizerBorrowed<'static> = ComposingNormalizerBorrowed::new_nfkc();

/// Characters drawn like a slash, a backslash or dots: the division,
/// fraction and big solidus, the set minus and reverse solidus operators,
/// the full-width solidus and reverse solidus, and the one and two dot
/// leaders.
fn is_look_alike(c: char) -> bool {
    matches!(
        c,
        '\u{2044}'
            | '\u{2215}'
            | '\u{2216}'
            | '\u{29f5}'
            | '\u{29f8}'
            | '\u{29f9}'
            | '\u{ff0f}'
            | '\u{ff3c}'
            | '\u{fe68}'
            | '\u{2024}'
            | '\u{2025}'
    )
}

/// The key two names collide on when they are equal on a file system
/// that ignores case or normalisation: NFKC, case folded (upper then
/// lower case, so `ß` meets `ss` and `ς` meets `σ`), then NFKC again.
/// `Ä` and `ä`, NFC and NFD `é`, `ﬁ` and `fi`, `K` and the Kelvin sign
/// all meet.
pub(crate) fn collision_key(name: &str) -> String {
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    let folded = NFKC.normalize(name).to_uppercase().to_lowercase();
    NFKC.normalize(&folded).into_owned()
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
            "Sample Title\u{2026}.cbz",
            "\u{2764}a",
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
            ("\u{3164}".as_bytes(), Control),
            ("a\u{115f}b".as_bytes(), Control),
            ("a\u{ffa0}".as_bytes(), Control),
            ("a\u{e0041}b".as_bytes(), Control),
            ("a\u{fe0f}b".as_bytes(), Control),
            ("a\u{e0100}".as_bytes(), Control),
            ("a\u{2028}b".as_bytes(), Control),
            (b" name.cbz", LeadingSpace),
            (" ".as_bytes(), LeadingSpace),
            ("a\u{2215}b".as_bytes(), LookAlike),
            ("a\u{ff0f}b".as_bytes(), LookAlike),
            ("a\u{2044}b".as_bytes(), LookAlike),
            ("a\u{ff3c}b".as_bytes(), LookAlike),
            ("\u{2024}\u{2024}".as_bytes(), LookAlike),
            ("\u{2025}".as_bytes(), LookAlike),
            ("\u{ff0e}\u{ff0e}".as_bytes(), LookAlike),
            ("\u{ff0e}".as_bytes(), LookAlike),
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

    #[test]
    fn collision_keys_fold_case_and_normalisation() {
        let same = [
            ("\u{c4}rger.cbz", "\u{e4}rger.CBZ"),
            ("caf\u{e9}", "cafe\u{301}"),
            ("\u{fb01}le", "file"),
            ("\u{212a}elvin", "kelvin"),
            ("Stra\u{df}e", "STRASSE"),
            ("\u{3a3}\u{3bf}\u{3c2}", "\u{3c3}\u{3bf}\u{3c3}"),
            ("ABC", "abc"),
        ];
        for (a, b) in same {
            assert_eq!(collision_key(a), collision_key(b), "{a} {b}");
        }
        assert_ne!(collision_key("a"), collision_key("b"));
        assert_ne!(collision_key("\u{e9}"), collision_key("e"));
    }
}
