// SPDX-FileCopyrightText: 2026 The Nimbus contributors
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

use domain::episode::{EpisodeRange, Season};
use domain::library::Number;
use icu_normalizer::ComposingNormalizerBorrowed;
use parser::anime;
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

/// `original` without its extension, when it has a real one: at most
/// five characters, no space.
fn original_stem(original: &str) -> &str {
    original
        .rsplit_once('.')
        .filter(|(stem, ext)| !stem.is_empty() && ext.len() <= 5 && !ext.contains(' '))
        .map_or(original, |(stem, _)| stem)
}

/// The stem (the name before any clash suffix and extension) of a book
/// whose torrent file or folder is named `original`, in the work folder
/// `work`: `<work> v01`, or `<work> v01 - <original stem>` when the
/// numbers are unsure, or `<work> - <original stem>` without any.
#[must_use]
pub fn book_stem(work: &str, original: &str) -> String {
    let stem = original_stem(original);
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

/// Longest episode stem, in bytes: shorter than a book's, so that a
/// companion's language and label, its clash suffix and its extension fit
/// after it within 255 bytes.
pub const MAX_EPISODE_STEM_BYTES: usize = 180;

/// Longest label kept in a companion's name, in bytes.
pub const MAX_LABEL_BYTES: usize = 32;

/// The folder inside the work folder that holds specials, films and
/// other extras, and episodes of season 0.
pub const SPECIALS: &str = "Specials";

/// The folder inside the work folder that holds the fonts subtitles use.
pub const FONTS: &str = "Fonts";

/// What our numbers say of one video file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EpisodeNumbers {
    /// What it holds.
    pub kind: anime::Kind,
    /// Its season, if known.
    pub season: Option<Season>,
    /// Its episodes, if known; for an extra, its number within its kind.
    pub episodes: Option<EpisodeRange>,
    /// Whether the numbers are sure enough to name it by alone.
    pub sure: bool,
}

/// Where in the work folder an episode goes, and its stem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeName {
    /// The folder inside the work folder (`Season 02`, `Specials`), or
    /// `None` for the work folder itself.
    pub folder: Option<String>,
    /// The name before any clash suffix and extension.
    pub stem: String,
}

/// An episode number as names write it: at least two digits, and the
/// fraction, if any, without trailing zeros (`05`, `12.5`, `105`).
fn episode_number(n: Number) -> String {
    let t = n.thousandths();
    let mut out = format!("{:02}", t / 1000);
    if !t.is_multiple_of(1000) {
        let fraction = format!("{:03}", t % 1000);
        let _ = write!(out, ".{}", fraction.trim_end_matches('0'));
    }
    out
}

/// `E05` or `E01-E02`, after `prefix` (`E` for episodes, empty for an
/// extra's own number).
fn episode_range(range: EpisodeRange, prefix: &str) -> String {
    let mut out = format!("{prefix}{}", episode_number(range.start().number()));
    if !range.is_single() {
        let _ = write!(out, "-{prefix}{}", episode_number(range.end().number()));
    }
    out
}

/// The word an extra's name gives its kind, as the parser reads it back.
const fn kind_word(kind: anime::Kind) -> &'static str {
    match kind {
        anime::Kind::Regular => "",
        anime::Kind::Special => "SP",
        anime::Kind::Ova => "OVA",
        anime::Kind::Oad => "OAD",
        anime::Kind::Ona => "ONA",
        anime::Kind::Movie => "Movie",
        anime::Kind::Recap => "Recap",
        anime::Kind::CreditlessOpening => "NCOP",
        anime::Kind::CreditlessEnding => "NCED",
        anime::Kind::Preview => "PV",
    }
}

/// The folder and stem of a video whose torrent file is named `original`,
/// in the work folder `work`, from our numbers:
///
/// - an episode of a known season: `Season 02/<work> - S02E05`, a range
///   as `S02E01-E02`; season 0 goes to `Specials/` (`S00E01`);
/// - an episode with no season: `<work> - E05`, in the work folder;
/// - a special, OVA, film or other extra: `Specials/<work> - OVA 01`;
/// - without a number, or unsure ones, the original stem, cleaned, after
///   ` - `, as for books.
///
/// The version (`v2`) is never kept.
#[must_use]
pub fn episode(work: &str, numbers: &EpisodeNumbers, original: &str) -> EpisodeName {
    let (folder, marker) = match (numbers.kind, numbers.season, numbers.episodes) {
        (anime::Kind::Regular, Some(season), episodes) if season.get() == 0 => (
            Some(SPECIALS.to_owned()),
            episodes.map(|e| format!("S00{}", episode_range(e, "E"))),
        ),
        (anime::Kind::Regular, Some(season), Some(episodes)) => (
            Some(format!("Season {:02}", season.get())),
            Some(format!(
                "S{:02}{}",
                season.get(),
                episode_range(episodes, "E")
            )),
        ),
        (anime::Kind::Regular, _, episodes) => (None, episodes.map(|e| episode_range(e, "E"))),
        (kind, _, episodes) => {
            let label = kind_word(kind);
            (
                Some(SPECIALS.to_owned()),
                Some(match episodes {
                    Some(e) => format!("{label} {}", episode_range(e, "")),
                    None => label.to_owned(),
                }),
            )
        }
    };
    let kept = clean(original_stem(original), MAX_EPISODE_STEM_BYTES);
    let sure = numbers.sure && numbers.episodes.is_some();
    let name = match (marker, kept) {
        (Some(marker), Some(kept)) if !sure => {
            format!("{work} - {marker} - {kept}")
        }
        (Some(marker), _) => format!("{work} - {marker}"),
        (None, Some(kept)) => format!("{work} - {kept}"),
        (None, None) => format!("{work} - episode"),
    };
    let stem = clean(&name, MAX_EPISODE_STEM_BYTES)
        .unwrap_or_else(|| cut(work, MAX_EPISODE_STEM_BYTES).to_owned());
    EpisodeName { folder, stem }
}

/// The stem of try `attempt` (from 1) at placing a companion of the
/// video placed as `video` (its stem, clash suffix included), from what
/// of the companion's own name is not its video's (`suffix`, as the
/// scanner pairs it): `<video>.<label>.<language>`, either part left out
/// when there is none, so the scanner reads the same language and label
/// back. The label is cleaned and cut to [`MAX_LABEL_BYTES`]; the
/// language is a tag the scanner took (`en`, `es-419`).
///
/// A clash suffix goes into the label (`<video>.Signs (2).en`, or
/// `<video>.(2).en` without one): after the language it would hide the
/// language, and on the video's stem the scanner would pair it with
/// another video (`<video> (2)`).
#[must_use]
pub fn companion(video: &str, suffix: &str, attempt: u32) -> String {
    let (language, label) = crate::services::scan::video::language_and_label(suffix);
    let mut label = label
        .map(|l| l.replace('.', " "))
        .and_then(|l| clean(&l, MAX_LABEL_BYTES));
    let clash = (attempt > 1).then(|| format!("({attempt})"));
    if let Some(clash) = &clash {
        label = Some(match label {
            Some(label) => format!("{label} {clash}"),
            None => clash.clone(),
        });
    }
    let mut name = video.to_owned();
    for part in [label, language].into_iter().flatten() {
        name.push('.');
        name.push_str(&part);
    }
    if torrent::names::check_component(name.as_bytes()).is_ok() {
        return name;
    }
    match clash {
        Some(clash) => format!("{video}.{clash}"),
        None => video.to_owned(),
    }
}

/// The stem of a font whose torrent file is named `original`, placed in
/// the work's [`FONTS`] folder: its own stem, cleaned, or `font` when
/// nothing of it is left. Subtitles find a font by the family it holds,
/// never by its file name.
#[must_use]
pub fn font(original: &str) -> String {
    clean(original_stem(original), MAX_STEM_BYTES).unwrap_or_else(|| "font".to_owned())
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
        assert_eq!(
            book_stem("Example Manga", "Extra.Sidestory"),
            "Example Manga - Extra.Sidestory"
        );
    }

    fn numbers(
        kind: anime::Kind,
        season: Option<u32>,
        episodes: Option<(u32, u32)>,
        sure: bool,
    ) -> EpisodeNumbers {
        let n = |t| domain::episode::EpisodeNumber::new(Number::from_thousandths(t));
        EpisodeNumbers {
            kind,
            season: season.map(Season::new),
            episodes: episodes.and_then(|(a, b)| EpisodeRange::new(n(a), n(b))),
            sure,
        }
    }

    fn name(folder: Option<&str>, stem: &str) -> EpisodeName {
        EpisodeName {
            folder: folder.map(str::to_owned),
            stem: stem.to_owned(),
        }
    }

    #[test]
    fn episodes_are_named_by_season_and_number() {
        use anime::Kind::{CreditlessOpening, Movie, Ova, Regular, Special};
        let work = "Example Anime";
        let original = "[Group] Ex Anime - 05v2 [1080p].mkv";
        let cases = [
            (
                numbers(Regular, Some(2), Some((5000, 5000)), true),
                name(Some("Season 02"), "Example Anime - S02E05"),
            ),
            (
                numbers(Regular, None, Some((5000, 5000)), true),
                name(None, "Example Anime - E05"),
            ),
            (
                numbers(Regular, Some(1), Some((105_000, 105_000)), true),
                name(Some("Season 01"), "Example Anime - S01E105"),
            ),
            (
                numbers(Regular, Some(1), Some((5500, 5500)), true),
                name(Some("Season 01"), "Example Anime - S01E05.5"),
            ),
            // A multi-episode file is named with its range.
            (
                numbers(Regular, Some(1), Some((1000, 2000)), true),
                name(Some("Season 01"), "Example Anime - S01E01-E02"),
            ),
            (
                numbers(Regular, None, Some((1000, 12_000)), true),
                name(None, "Example Anime - E01-E12"),
            ),
            // Season 0 holds the specials.
            (
                numbers(Regular, Some(0), Some((1000, 1000)), true),
                name(Some("Specials"), "Example Anime - S00E01"),
            ),
            (
                numbers(Ova, None, Some((1000, 1000)), true),
                name(Some("Specials"), "Example Anime - OVA 01"),
            ),
            (
                numbers(Special, Some(2), Some((2000, 2000)), true),
                name(Some("Specials"), "Example Anime - SP 02"),
            ),
            (
                numbers(CreditlessOpening, None, Some((1000, 2000)), true),
                name(Some("Specials"), "Example Anime - NCOP 01-02"),
            ),
            // Unsure numbers, or none, keep the original stem.
            (
                numbers(Movie, None, None, false),
                name(
                    Some("Specials"),
                    "Example Anime - Movie - [Group] Ex Anime - 05v2 [1080p]",
                ),
            ),
            (
                numbers(Regular, None, Some((5000, 5000)), false),
                name(
                    None,
                    "Example Anime - E05 - [Group] Ex Anime - 05v2 [1080p]",
                ),
            ),
            (
                numbers(Regular, Some(3), None, false),
                name(None, "Example Anime - [Group] Ex Anime - 05v2 [1080p]"),
            ),
        ];
        for (numbers, want) in cases {
            assert_eq!(episode(work, &numbers, original), want, "{numbers:?}");
        }
        assert_eq!(
            episode(work, &numbers(Regular, None, None, false), "...mkv"),
            name(None, "Example Anime - episode")
        );
        assert_eq!(
            episode(work, &numbers(Regular, None, None, false), "..."),
            name(None, "Example Anime - episode")
        );
    }

    /// A clash suffix is not read as a number: `Example Anime - E05 (2)`
    /// is still episode 5, so a second copy never syncs another episode.
    #[test]
    fn clashing_episode_names_read_back_as_the_same_numbers() {
        use anime::Kind::{Ova, Regular};
        let cases = [
            numbers(Regular, Some(2), Some((5000, 5000)), true),
            numbers(Regular, None, Some((7000, 7000)), true),
            numbers(Regular, Some(1), Some((1000, 2000)), true),
            numbers(Regular, Some(0), Some((3000, 3000)), true),
            numbers(Ova, None, Some((1000, 1000)), true),
        ];
        for work in ["Example Anime", "Example Anime 2"] {
            for numbers in cases {
                let placed = episode(work, &numbers, "x.mkv");
                for n in [2, 3, 12, MAX_SUFFIX] {
                    let name = attempt(&placed.stem, n, "mkv");
                    let read = anime::parse(&name);
                    let (season, episodes) = parser::episodes::file_numbers(&read);
                    assert_eq!(read.kind, numbers.kind, "{name}");
                    assert_eq!(episodes, numbers.episodes, "{name}");
                    if numbers.kind == Regular {
                        assert_eq!(season, numbers.season, "{name}");
                    }
                    assert_eq!(read.title.as_deref(), Some(work), "{name}");
                }
            }
        }
    }

    #[test]
    fn episode_names_read_back_as_the_same_numbers() {
        use anime::Kind::{Ova, Regular, Special};
        let cases = [
            numbers(Regular, Some(2), Some((5000, 5000)), true),
            numbers(Regular, None, Some((7000, 7000)), true),
            numbers(Regular, Some(1), Some((12_500, 12_500)), true),
            numbers(Regular, Some(1), Some((1000, 2000)), true),
            numbers(Regular, Some(0), Some((3000, 3000)), true),
            numbers(Ova, None, Some((1000, 1000)), true),
            numbers(Special, None, Some((4000, 4000)), true),
        ];
        // Titles that end with a number or hold a dash stay titles.
        for work in ["Example Anime", "Example Anime 2", "Example - Side Story"] {
            for numbers in cases {
                let placed = episode(work, &numbers, "x.mkv");
                let read = anime::parse(&format!("{}.mkv", placed.stem));
                let (season, episodes) = parser::episodes::file_numbers(&read);
                assert_eq!(read.kind, numbers.kind, "{}", placed.stem);
                assert_eq!(episodes, numbers.episodes, "{}", placed.stem);
                if numbers.kind == Regular {
                    assert_eq!(season, numbers.season, "{}", placed.stem);
                }
                assert_eq!(read.title.as_deref(), Some(work), "{}", placed.stem);
            }
        }
    }

    #[test]
    fn hostile_video_names_never_leave_the_work_folder() {
        let unsure = numbers(anime::Kind::Regular, None, Some((1000, 1000)), false);
        for original in [
            "../../.secret/../x.mkv",
            "/etc/passwd",
            "a\\b.mkv",
            "\u{202e}vkm.exe",
            "CON.mkv",
        ] {
            let placed = episode("Example Anime", &unsure, original);
            assert!(
                !placed.stem.contains(['/', '\\']) && !placed.stem.starts_with('.'),
                "{placed:?}"
            );
            assert!(torrent::names::check_component(placed.stem.as_bytes()).is_ok());
        }
        let long = format!("{}.mkv", "Long Original Name ".repeat(20));
        let placed = episode(&"Example Anime ".repeat(20), &unsure, &long);
        assert!(placed.stem.len() <= MAX_EPISODE_STEM_BYTES);
    }

    #[test]
    fn companions_keep_their_label_and_language() {
        let video = "Example Anime - S02E05";
        assert_eq!(
            companion(video, "es-419", 1),
            "Example Anime - S02E05.es-419"
        );
        assert_eq!(
            companion(video, "Signs.en", 1),
            "Example Anime - S02E05.Signs.en"
        );
        assert_eq!(companion(video, "", 1), video);
        // A clash suffix goes into the label, never after the language
        // nor onto the video's stem.
        assert_eq!(companion(video, "en", 2), "Example Anime - S02E05.(2).en");
        assert_eq!(
            companion(video, "Signs.en", 3),
            "Example Anime - S02E05.Signs (3).en"
        );
        assert_eq!(companion(video, "", 2), "Example Anime - S02E05.(2)");
        assert_eq!(
            companion(video, "English", 1),
            "Example Anime - S02E05.English"
        );
        // Hostile suffixes are cleaned; a separator never gets through.
        assert_eq!(
            companion(video, "../../x/..", 1),
            "Example Anime - S02E05.x"
        );
        let long = companion(video, &"Label ".repeat(40), 1);
        assert!(long.len() <= video.len() + 1 + MAX_LABEL_BYTES, "{long}");
        // The scanner reads back what was kept.
        for suffix in ["es-419", "Signs.en", "[pt-BR] Full", "English"] {
            let placed = companion(video, suffix, 1);
            let rest = placed.strip_prefix(video).unwrap();
            let rest = rest.strip_prefix('.').unwrap_or(rest);
            assert_eq!(
                crate::services::scan::video::language_and_label(rest),
                crate::services::scan::video::language_and_label(suffix),
                "{suffix}"
            );
        }
        // The longest episode stem, a clash suffix and an extension still
        // fit in a file name.
        let widest = format!("{} (9999)", "a".repeat(MAX_EPISODE_STEM_BYTES));
        let name = attempt(
            &companion(&widest, &format!("{}.zh-Hans", "b".repeat(80)), MAX_SUFFIX),
            1,
            "ass",
        );
        assert!(name.len() <= 255, "{}", name.len());
    }

    #[test]
    fn fonts_keep_their_cleaned_stem() {
        assert_eq!(font("Example Sans Bold.ttf"), "Example Sans Bold");
        assert_eq!(font("../.hidden.otf"), "hidden");
        assert_eq!(font("....ttf"), "font");
        assert_eq!(font(".."), "font");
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
