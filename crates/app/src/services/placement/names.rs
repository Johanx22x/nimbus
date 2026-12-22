// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The names placement gives the folders and files it creates (ADR 0020).
//!
//! A work folder is named after the work's title; a book after the work
//! and the numbers our parser reads in the torrent's file name, keeping
//! the original stem, cleaned, only where those numbers are unsure. Every
//! name goes through [`clean`]: it is repaired rather than refused, since
//! a title is the user's work and must be placed somewhere, and the result
//! must then pass the torrent crate's own checks
//! ([`torrent::names::check_component`]), or the fallback is used.

use std::fmt::Write as _;

use icu_normalizer::ComposingNormalizerBorrowed;
use parser::manga::{self, Confidence, Kind, MangaName, NumberRange, Parsed};
use torrent::names::NameError;

/// Longest work folder name, in bytes (ADR 0020).
pub const MAX_FOLDER_BYTES: usize = 120;

/// Longest file or chapter folder name before its clash suffix and
/// extension, in bytes: with ` (9999)` and `.epub` it stays well under
/// the common 255-byte limit.
pub const MAX_STEM_BYTES: usize = 230;

/// Most clash suffixes tried for one name, ` (2)` to ` (MAX_SUFFIX)`.
pub const MAX_SUFFIX: u32 = 9_999;

const NFC: ComposingNormalizerBorrowed<'static> = ComposingNormalizerBorrowed::new_nfc();
const NFKC: ComposingNormalizerBorrowed<'static> = ComposingNormalizerBorrowed::new_nfkc();

/// `raw` made into one safe path component of at most `max_bytes` bytes,
/// or `None` when nothing is left of it.
///
/// In order: Unicode NFC; control, invisible and reordering characters
/// dropped; path separators, characters that look like or normalise to
/// one, and characters file systems reserve turned into spaces (a colon
/// into ` - `); characters that normalise to dots written as those dots;
/// NFC again, for a letter and its accent a dropped character kept
/// apart; runs of white space made one space; leading dots, dashes and spaces
/// and trailing dots and spaces trimmed; cut to `max_bytes` on a
/// character boundary; a device name given a `_`.
#[must_use]
pub fn clean(raw: &str, max_bytes: usize) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    for c in NFC.normalize(raw).chars() {
        if c.is_whitespace() {
            out.push(' ');
            continue;
        }
        if domain::text::is_hidden(c) {
            continue;
        }
        match c {
            ':' => out.push_str(" - "),
            // Separators, reserved characters, and what the torrent
            // crate refuses as looking like a separator.
            '/' | '\\' | '<' | '>' | '"' | '|' | '?' | '*' | '\u{2044}' | '\u{2215}'
            | '\u{2216}' | '\u{29f5}' | '\u{29f8}' | '\u{29f9}' | '\u{ff0f}' | '\u{ff3c}'
            | '\u{fe68}' => out.push(' '),
            '\u{2024}' => out.push('.'),
            '\u{2025}' => out.push_str(".."),
            c if c.is_ascii() => out.push(c),
            c => {
                let mut buf = [0; 4];
                let normal = NFKC.normalize(c.encode_utf8(&mut buf));
                if normal.contains(['/', '\\']) {
                    out.push(' ');
                } else if !normal.is_empty() && normal.chars().all(|n| n == '.') {
                    out.push_str(&normal);
                } else {
                    out.push(c);
                }
            }
        }
    }
    // What was dropped may have kept a letter from its accent: composed
    // again, so the name is NFC and cleaning it again changes nothing.
    let out = NFC.normalize(&out);
    let joined = out
        .split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut name = trim(cut(&joined, max_bytes)).to_owned();
    // A device name, by the torrent crate's own rule (`COM0`, `LPT¹`,
    // `CONIN$` and the rest), gets a `_` after its stem, with room made
    // for it within the limit.
    if torrent::names::check_component(name.as_bytes()) == Err(NameError::DeviceName) {
        name.truncate(cut(&name, max_bytes.saturating_sub(1)).len());
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ');
        name.insert(stem.len(), '_');
        // The start was trimmed already; the cut may leave a dot or space.
        while name.ends_with(['.', ' ']) {
            name.pop();
        }
    }
    (!name.is_empty() && torrent::names::check_component(name.as_bytes()).is_ok()).then_some(name)
}

fn trim(name: &str) -> &str {
    name.trim_start_matches(['.', '-', ' '])
        .trim_end_matches(['.', ' '])
}

/// `text` cut to at most `max_bytes` bytes on a character boundary.
fn cut(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The work folder for a work titled `title`, or `None` when nothing of
/// the title can be used.
#[must_use]
pub fn work_folder(title: &str) -> Option<String> {
    clean(title, MAX_FOLDER_BYTES)
}

/// The fallback work folder of a download with nothing to name it by.
#[must_use]
pub fn fallback_folder(download: i64) -> String {
    format!("Download {download}")
}

/// Whether a parsed number is sure enough to name a book by alone.
fn sure(parsed: &Parsed) -> bool {
    parsed.confidence >= Confidence::Medium
}

fn number(n: manga::Number, width: usize) -> String {
    let mut out = format!("{:0width$}", n.whole);
    if n.thousandths != 0 {
        let fraction = format!("{:03}", n.thousandths);
        let _ = write!(out, ".{}", fraction.trim_end_matches('0'));
    }
    out
}

fn range(prefix: char, range: NumberRange, width: usize) -> String {
    let mut out = format!("{prefix}{}", number(range.start, width));
    if range.is_range() {
        let _ = write!(out, "-{}", number(range.end, width));
    }
    out
}

/// The numbers of a parsed name, as `v01`, `c001`, `v01 c001` or a range
/// (`v01-03`), and whether they are sure. `None` without any number.
fn numbers(name: &MangaName) -> Option<(String, bool)> {
    let mut parts = Vec::new();
    let mut all_sure = name.kind == Kind::Regular;
    if let Some(volume) = &name.volume {
        parts.push(range('v', volume.range, 2));
        all_sure &= sure(volume);
    }
    if let Some(chapter) = &name.chapter {
        parts.push(range('c', chapter.range, 3));
        all_sure &= sure(chapter);
    }
    if parts.is_empty() {
        let unmarked = name.unmarked.as_ref()?;
        // A bare number could be either: kept, never sure.
        parts.push(range('#', unmarked.range, 2));
        all_sure = false;
    }
    Some((parts.join(" "), all_sure))
}

/// The stem (the name before any clash suffix and extension) of a book
/// whose torrent file or folder is named `original`, in the work folder
/// `work`: `<work> v01`, or `<work> v01 - <original stem>` when the
/// numbers are unsure, or `<work> - <original stem>` without any.
#[must_use]
pub fn book_stem(work: &str, original: &str) -> String {
    let stem = original
        .rsplit_once('.')
        .filter(|(stem, ext)| !stem.is_empty() && ext.len() <= 5 && !ext.contains(' '))
        .map_or(original, |(stem, _)| stem);
    let parsed = manga::parse_name(original);
    let kept = clean(stem, MAX_STEM_BYTES);
    let name = match (numbers(&parsed), kept) {
        (Some((numbers, true)), _) | (Some((numbers, false)), None) => {
            format!("{work} {numbers}")
        }
        (Some((numbers, false)), Some(kept)) => format!("{work} {numbers} - {kept}"),
        (None, Some(kept)) => format!("{work} - {kept}"),
        (None, None) => format!("{work} - book"),
    };
    clean(&name, MAX_STEM_BYTES).unwrap_or_else(|| cut(work, MAX_STEM_BYTES).to_owned())
}

/// The name of try `attempt` (from 1) at placing `stem` with the
/// extension `ext` (lowercase, without the dot; empty for a folder):
/// `stem.ext`, then `stem (2).ext`, `stem (3).ext` and so on.
#[must_use]
pub fn attempt(stem: &str, attempt: u32, ext: &str) -> String {
    let mut name = stem.to_owned();
    if attempt > 1 {
        let _ = write!(name, " ({attempt})");
    }
    if !ext.is_empty() {
        name.push('.');
        name.push_str(ext);
    }
    name
}

/// The stem of page `index` (from 0) of a chapter of `count` images:
/// numbered in reading order, as wide as the largest number and at least
/// three digits.
#[must_use]
pub fn page(index: usize, count: usize) -> String {
    let width = count.to_string().len().max(3);
    format!("{:0width$}", index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_names_become_one_safe_component() {
        let cases = [
            ("../../etc/passwd", Some("etc passwd")),
            ("a/b\\c", Some("a b c")),
            (".hidden", Some("hidden")),
            ("...", None),
            ("..", None),
            ("", None),
            ("   ", None),
            ("-rf", Some("rf")),
            ("CON", Some("CON_")),
            ("nul.cbz", Some("nul_.cbz")),
            ("Example\u{202e}Title", Some("ExampleTitle")),
            ("Example\u{200b} Title\u{0007}", Some("Example Title")),
            ("Example: Subtitle", Some("Example - Subtitle")),
            ("Why? <Really> \"so\" | *", Some("Why Really so")),
            ("Example ／ Other ∕ Third", Some("Example Other Third")),
            ("．．", None),
            ("Wait‥ ", Some("Wait")),
            ("Tab\tand\nnewline", Some("Tab and newline")),
            ("Ends with dots...", Some("Ends with dots")),
            // What normalises (NFKC) to a slash or to dots is repaired.
            ("Care \u{2105} Example", Some("Care Example")),
            ("\u{ff0e}hidden", Some("hidden")),
            ("Wait\u{ff0e}", Some("Wait")),
            // Every device name the torrent crate refuses is repaired.
            ("COM0", Some("COM0_")),
            ("lpt\u{b9}.cbz", Some("lpt\u{b9}_.cbz")),
            ("CONIN$", Some("CONIN$_")),
            ("CON .cbz", Some("CON_ .cbz")),
        ];
        for (raw, want) in cases {
            assert_eq!(clean(raw, 120).as_deref(), want, "{raw:?}");
        }
    }

    #[test]
    fn names_are_nfc_and_cut_on_a_character_boundary() {
        // "é" as e and a combining acute accent becomes one character.
        assert_eq!(clean("Cafe\u{301}", 120).as_deref(), Some("Caf\u{e9}"));
        let long = "名".repeat(100);
        let cut = clean(&long, MAX_FOLDER_BYTES).unwrap();
        assert!(cut.len() <= MAX_FOLDER_BYTES);
        assert_eq!(cut, "名".repeat(40));
        // A cut that leaves a trailing space trims it.
        let spaced = format!("{} b", "a".repeat(119));
        assert_eq!(clean(&spaced, 120).unwrap(), "a".repeat(119));
    }

    #[test]
    fn a_dropped_character_does_not_keep_an_accent_apart() {
        // Found by the placement_name fuzz target: a NUL between a letter
        // and its combining accent kept NFC from composing them, and the
        // name, once the NUL was dropped, was not NFC.
        for raw in ["e\0\u{301}", "Cafe\u{200b}\u{301}", "e\u{202e}\u{301}"] {
            let name = clean(raw, 120).unwrap();
            assert!(name.ends_with('\u{e9}'), "{raw:?} gave {name:?}");
            assert_eq!(clean(&name, 120), Some(name.clone()));
        }
    }

    #[test]
    fn every_cleaned_name_passes_the_torrent_checks() {
        let samples = [
            "\u{feff}Example",
            "COM1.txt",
            " lead",
            "trail ",
            "a:b",
            "Ex\u{2215}ample",
            "\u{2024}\u{2024}x",
            "ｆｕｌｌ",
            "x\u{e0001}y",
        ];
        // Each is repaired into a name, not refused, and passes.
        for raw in samples {
            let name = clean(raw, 255).unwrap_or_else(|| panic!("{raw:?} refused"));
            assert!(
                torrent::names::check_component(name.as_bytes()).is_ok(),
                "{raw:?} gave {name:?}"
            );
        }
        // A device name cut to the limit stays within it.
        let device = clean("COM1", 4).unwrap();
        assert!(device.len() <= 4 && torrent::names::check_component(device.as_bytes()).is_ok());
    }

    #[test]
    fn books_are_named_by_our_numbers() {
        assert_eq!(
            book_stem("Example Manga", "Example Manga v01.cbz"),
            "Example Manga v01"
        );
        assert_eq!(
            book_stem("Example Manga", "[Group] Ex Manga - Vol.3 (Digital).cbz"),
            "Example Manga v03"
        );
        assert_eq!(
            book_stem("Example Manga", "v01-03.cbz"),
            "Example Manga v01-03"
        );
        assert_eq!(
            book_stem("Example Manga", "Example Manga c012.5.cbz"),
            "Example Manga c012.5"
        );
        // A bare number is unsure: the stem stays.
        assert_eq!(
            book_stem("Example Manga", "Example 7.cbz"),
            "Example Manga #07 - Example 7"
        );
        // No number at all.
        assert_eq!(
            book_stem("Example Manga", "Artbook.epub"),
            "Example Manga - Artbook"
        );
        // A hostile file name never leaks a separator or a dot prefix.
        let hostile = book_stem("Example Manga", "../../.secret/../x.cbz");
        assert!(
            !hostile.contains('/') && !hostile.starts_with('.'),
            "{hostile}"
        );
    }

    #[test]
    fn long_names_stay_within_a_file_name_with_any_suffix() {
        let work = work_folder(&"Example Manga ".repeat(20)).unwrap();
        assert!(work.len() <= MAX_FOLDER_BYTES);
        let original = format!("{} 7.cbz", "Long Original Name ".repeat(20));
        let stem = book_stem(&work, &original);
        assert!(stem.len() <= MAX_STEM_BYTES, "{}", stem.len());
        let last = attempt(&stem, MAX_SUFFIX, "epub");
        assert!(last.len() <= 255, "{}", last.len());
        assert!(torrent::names::check_component(last.as_bytes()).is_ok());
    }

    #[test]
    fn only_a_real_extension_is_taken_off_the_kept_stem() {
        assert_eq!(
            book_stem("Example Manga", "Extra. Side story"),
            "Example Manga - Extra. Side story"
        );
    }

    #[test]
    fn clashes_and_pages_are_numbered() {
        assert_eq!(attempt("Example v01", 1, "cbz"), "Example v01.cbz");
        assert_eq!(attempt("Example v01", 2, "cbz"), "Example v01 (2).cbz");
        assert_eq!(attempt("Example v01", 3, ""), "Example v01 (3)");
        assert_eq!(page(0, 12), "001");
        assert_eq!(page(1233, 1234), "1234");
    }
}
