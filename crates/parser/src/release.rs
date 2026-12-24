// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Manga release names, as feed items carry them (ADR 0021).
//!
//! A release name is a file name with more around it: a group in brackets
//! at either end, generic tags such as `(Digital)` or `Complete`, and
//! volume or chapter ranges. [`parse`] reads all of it. Numbers, the
//! title and the kind come from [`crate::manga`]; this module adds the
//! group, the tags, the languages and the release-level cleanup around
//! them.
//!
//! Names come from feeds the user added and are untrusted: input is cut
//! to [`MAX_INPUT`] bytes, control and invisible characters are dropped
//! ([`domain::text`]), and every step is linear in the input. The group is opaque
//! text for display only: it is never compared with a list in code.

use domain::text::{is_hidden, is_invisible, is_modifier};

use crate::manga::{self, Kind, Parsed};

/// Longest input read, in bytes; the rest is ignored. A longer name is
/// cut at the last character boundary before this.
pub const MAX_INPUT: usize = 1024;

/// Longest group kept, in characters; a longer bracket is not a group.
pub const MAX_GROUP: usize = 64;

/// A generic word a release name may carry. The list is fixed (ADR 0021)
/// and holds no names: only words that describe any release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tag {
    /// A digital edition.
    Digital,
    /// Scanned from print.
    Scan,
    /// In colour.
    Colour,
    /// An omnibus edition: several volumes in one book.
    Omnibus,
    /// The whole series.
    Complete,
    /// Many volumes or chapters in one release.
    Batch,
    /// Includes extra material.
    Extras,
}

/// Words for each tag, in lowercase, matched as whole words.
const TAG_WORDS: &[(&str, Tag)] = &[
    ("digital", Tag::Digital),
    ("scan", Tag::Scan),
    ("scans", Tag::Scan),
    ("scanned", Tag::Scan),
    ("colour", Tag::Colour),
    ("color", Tag::Colour),
    ("coloured", Tag::Colour),
    ("colored", Tag::Colour),
    ("colourised", Tag::Colour),
    ("colourized", Tag::Colour),
    ("colorized", Tag::Colour),
    ("omnibus", Tag::Omnibus),
    ("complete", Tag::Complete),
    ("batch", Tag::Batch),
    ("extras", Tag::Extras),
    ("extra", Tag::Extras),
    ("bonus", Tag::Extras),
    ("omake", Tag::Extras),
];

/// The language a release says it is in, from a word in its name. Data
/// only: shown to the user as a hint, never used to pick a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Language {
    /// English.
    English,
    /// Japanese, said as a language.
    Japanese,
    /// Untranslated: the original release, usually Japanese.
    Raw,
    /// Spanish.
    Spanish,
    /// French.
    French,
    /// German.
    German,
    /// Italian.
    Italian,
    /// Portuguese.
    Portuguese,
    /// Chinese.
    Chinese,
    /// Korean.
    Korean,
}

/// Language names, in lowercase, matched as whole words: in any bracket,
/// or after the title outside brackets.
const LANGUAGE_WORDS: &[(&str, Language)] = &[
    ("english", Language::English),
    ("japanese", Language::Japanese),
    ("raw", Language::Raw),
    ("raws", Language::Raw),
    ("spanish", Language::Spanish),
    ("español", Language::Spanish),
    ("espanol", Language::Spanish),
    ("castellano", Language::Spanish),
    ("french", Language::French),
    ("français", Language::French),
    ("francais", Language::French),
    ("german", Language::German),
    ("deutsch", Language::German),
    ("italian", Language::Italian),
    ("italiano", Language::Italian),
    ("portuguese", Language::Portuguese),
    ("português", Language::Portuguese),
    ("portugues", Language::Portuguese),
    ("chinese", Language::Chinese),
    ("korean", Language::Korean),
];

/// Short language codes, in lowercase. Two or three letters are common
/// words too (`de`, `it`, `es`), so a code counts only inside a bracket
/// that holds nothing but generic words: `[EN]`, `(Digital, JP)`.
const LANGUAGE_CODES: &[(&str, Language)] = &[
    ("en", Language::English),
    ("eng", Language::English),
    ("jp", Language::Japanese),
    ("jpn", Language::Japanese),
    ("ja", Language::Japanese),
    ("es", Language::Spanish),
    ("esp", Language::Spanish),
    ("spa", Language::Spanish),
    ("fr", Language::French),
    ("fre", Language::French),
    ("fra", Language::French),
    ("de", Language::German),
    ("ger", Language::German),
    ("deu", Language::German),
    ("it", Language::Italian),
    ("ita", Language::Italian),
    ("pt", Language::Portuguese),
    ("por", Language::Portuguese),
    ("zh", Language::Chinese),
    ("chi", Language::Chinese),
    ("zho", Language::Chinese),
    ("ko", Language::Korean),
    ("kr", Language::Korean),
    ("kor", Language::Korean),
];

/// Other generic words that may fill a bracket of tags, so that such a
/// bracket is not taken for a group: formats, quality, units, markers.
const FILLER_WORDS: &[&str] = &[
    "and", "with", "hq", "hd", "lq", "raw", "jpg", "jpeg", "png", "webp", "avif", "cbz", "cbr",
    "epub", "pdf", "zip", "rar", "kb", "kib", "mb", "mib", "gb", "gib", "v", "vol", "vols",
    "volume", "volumes", "c", "ch", "chap", "chapter", "chapters",
];

/// Plural or short unit words rewritten to a marker [`manga`] reads.
const PLURALS: &[(&str, &str)] = &[
    ("volumes", "Vol"),
    ("vols", "Vol"),
    ("chapters", "Ch"),
    ("chaps", "Ch"),
    ("chs", "Ch"),
];

/// What a manga release name says.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReleaseName {
    /// The text before the first number, without brackets: usually the
    /// series title.
    pub title: Option<String>,
    /// The volume or volume range, from a volume marker.
    pub volume: Option<Parsed>,
    /// The chapter or chapter range, from a chapter marker.
    pub chapter: Option<Parsed>,
    /// A number with no marker, when the name has neither a volume nor a
    /// chapter marker. Whether it counts volumes or chapters is unknown.
    pub unmarked: Option<Parsed>,
    /// Regular, extra or special. A release that covers a range, or adds
    /// extras with `+`, is regular and carries [`Tag::Extras`] instead.
    pub kind: Kind,
    /// The generic tags found, sorted, each once.
    pub tags: Vec<Tag>,
    /// The bracketed text taken for the releasing group, cleaned. Opaque:
    /// shown to the user as plain text, never matched in code.
    pub group: Option<String>,
    /// The languages the name says, sorted, each once; empty when it says
    /// none. Never guessed: only a language word or code in the name
    /// counts, and nothing in the group.
    pub languages: Vec<Language>,
}

impl ReleaseName {
    /// Whether the name carries `tag`.
    #[must_use]
    pub fn has(&self, tag: Tag) -> bool {
        self.tags.binary_search(&tag).is_ok()
    }
}

/// Parses one release name.
///
/// ```
/// use parser::release::{parse, Tag};
/// use parser::manga::Number;
/// let name = parse("[Group A] Sample Title v01-05 (Digital)");
/// assert_eq!(name.title.as_deref(), Some("Sample Title"));
/// assert_eq!(name.group.as_deref(), Some("Group A"));
/// let volume = name.volume.unwrap().range;
/// assert_eq!((volume.start, volume.end), (Number::whole(1), Number::whole(5)));
/// assert_eq!(name.tags, vec![Tag::Digital]);
/// ```
#[must_use]
pub fn parse(name: &str) -> ReleaseName {
    // The extension goes first, so a group bracket before it is still at
    // the end of the name: `... [Group A].cbz`.
    let mut chars = sanitise(manga::strip_extension(cut(name, MAX_INPUT)));
    let spans = brackets(&chars);

    let group = group_span(&chars, &spans).and_then(|span| {
        let text = clean(&chars[span.inner()]);
        // The group is not part of the name any more: blank it so that
        // neither the title nor the kind can see it.
        chars[span.open..=span.close].fill(' ');
        text
    });

    let mut bracketed = vec![false; chars.len()];
    // Inside a bracket of generic words only, where a short language
    // code counts. The group's bracket is blank by now.
    let mut generic = vec![false; chars.len()];
    for span in &spans {
        bracketed[span.open..=span.close].fill(true);
        let inner: String = chars[span.inner()].iter().collect();
        if is_generic(&inner) {
            generic[span.open..=span.close].fill(true);
        }
    }
    let core = rewrite_plurals(&chars);
    let (mut parsed, title_end) = manga::parse_with_end(&core);
    let words = words(&chars);

    // Outside brackets a tag word counts only after the title, which ends
    // at the first number: before it, the word belongs to the title (`The
    // Complete Atlas v01`). Tag words right before a volume or chapter
    // marker are the exception (`Sample Title Complete v01-10`), as long
    // as some title is left before them.
    let mut tags_from = title_end.map_or(chars.len(), manga::TitleEnd::at);
    if let Some(manga::TitleEnd::Marker(at)) = title_end {
        let run = tag_run_before(&chars, &bracketed, &words, at);
        if run < at {
            tags_from = run;
            let mut blanked: Vec<char> = core.chars().collect();
            blanked[run..at].fill(' ');
            parsed.title = manga::parse_name(&blanked.iter().collect::<String>()).title;
        }
    }

    let mut tags = Vec::new();
    let mut added_extras = false;
    for (k, word) in words.iter().enumerate() {
        let Some(tag) = tag_of(&word.text) else {
            continue;
        };
        if !bracketed[word.start] && word.start < tags_from {
            continue;
        }
        if tag == Tag::Extras && k > 0 && words[k - 1].joined_by_plus {
            added_extras = true;
        }
        tags.push(tag);
    }
    tags.sort_unstable();
    tags.dedup();

    let mut languages: Vec<Language> = words
        .iter()
        .filter_map(|word| {
            if let Some(language) = language_of(&word.text) {
                (bracketed[word.start] || word.start >= tags_from).then_some(language)
            } else {
                code_of(&word.text).filter(|_| generic[word.start])
            }
        })
        .collect();
    languages.sort_unstable();
    languages.dedup();

    let covers_range = [parsed.volume, parsed.chapter, parsed.unmarked]
        .into_iter()
        .flatten()
        .any(|p| p.range.is_range());
    let collection = tags
        .iter()
        .any(|t| matches!(t, Tag::Batch | Tag::Complete | Tag::Omnibus));
    let kind = if parsed.kind == Kind::Extra && (covers_range || collection || added_extras) {
        Kind::Regular
    } else {
        parsed.kind
    };
    if parsed.kind == Kind::Extra && !tags.contains(&Tag::Extras) {
        // `Side Story` and Japanese markers are extras the tag list has
        // no word for.
        tags.push(Tag::Extras);
        tags.sort_unstable();
    }

    ReleaseName {
        title: parsed.title,
        volume: parsed.volume,
        chapter: parsed.chapter,
        unmarked: parsed.unmarked,
        kind,
        tags,
        group,
        languages,
    }
}

/// Where the run of tag words that ends right before `at` starts, or `at`
/// when there is none. Only spaces and `-`, `,` or `.` may sit between
/// them, none may be in brackets, and some title text must come first.
fn tag_run_before(chars: &[char], bracketed: &[bool], words: &[Word], at: usize) -> usize {
    let separators = |range: std::ops::Range<usize>| {
        chars[range]
            .iter()
            .all(|c| c.is_whitespace() || matches!(c, '-' | ',' | '.'))
    };
    let mut run = at;
    for word in words.iter().rev().filter(|w| w.start < at) {
        let end = word.start + word.text.chars().count();
        if bracketed[word.start] || tag_of(&word.text).is_none() || !separators(end..run) {
            break;
        }
        run = word.start;
    }
    let title_left = chars[..run]
        .iter()
        .zip(bracketed)
        .any(|(c, inside)| !inside && c.is_alphanumeric());
    if title_left { run } else { at }
}

/// `name` cut to at most `max` bytes, at a character boundary.
pub(crate) fn cut(name: &str, max: usize) -> &str {
    if name.len() <= max {
        return name;
    }
    let mut end = max;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// The name as chars: control characters and line separators replaced
/// by spaces; invisible characters, variation selectors and joiners
/// ([`domain::text`]: bidi controls, zero-width characters, Hangul
/// fillers, tag characters) removed; and full-width ASCII and
/// underscores mapped as [`manga`] maps them, so bracket positions agree
/// with its own.
pub(crate) fn sanitise(name: &str) -> Vec<char> {
    name.chars()
        .filter(|&c| !is_invisible(c) && !is_modifier(c))
        .map(|c| match c {
            '_' | '\u{3000}' => ' ',
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(u32::from(c) - 0xfee0).unwrap_or(c),
            c if is_hidden(c) => ' ',
            c => c,
        })
        .collect()
}

/// A top-level bracketed part: the indices of its opening and closing
/// characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    pub(crate) open: usize,
    pub(crate) close: usize,
}

impl Span {
    pub(crate) fn inner(self) -> std::ops::Range<usize> {
        self.open + 1..self.close
    }
}

fn closing(c: char) -> Option<char> {
    match c {
        '[' => Some(']'),
        '(' => Some(')'),
        '{' => Some('}'),
        '【' => Some('】'),
        '「' => Some('」'),
        _ => None,
    }
}

/// The top-level bracketed parts, in order. When any bracket is left
/// unclosed or closed by the wrong character, there are none: like
/// [`manga`], the name is then read as plain text.
pub(crate) fn brackets(chars: &[char]) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut stack: Vec<(char, usize)> = Vec::new();
    for (i, &c) in chars.iter().enumerate() {
        if let Some(close) = closing(c) {
            stack.push((close, i));
        } else if let Some(&(close, open)) = stack.last()
            && c == close
        {
            stack.pop();
            if stack.is_empty() {
                spans.push(Span { open, close: i });
            }
        } else if matches!(c, ']' | ')' | '}' | '】' | '」') {
            return Vec::new();
        }
    }
    if stack.is_empty() { spans } else { Vec::new() }
}

/// The bracket taken for the group: the first bracket before any other
/// text that is not only generic words, or else the last bracket after
/// all other text, on the same condition.
fn group_span(chars: &[char], spans: &[Span]) -> Option<Span> {
    let candidate = |span: &Span| {
        let inner = &chars[span.inner()];
        inner.len() <= MAX_GROUP && clean(inner).is_some_and(|text| !is_generic(&text))
    };
    let blank = |range: std::ops::Range<usize>| chars[range].iter().all(|c| c.is_whitespace());

    let mut end = 0;
    for span in spans {
        if !blank(end..span.open) {
            break;
        }
        if candidate(span) {
            return Some(*span);
        }
        end = span.close + 1;
    }

    let mut start = chars.len();
    for span in spans.iter().rev() {
        if !blank(span.close + 1..start) {
            break;
        }
        if candidate(span) {
            return Some(*span);
        }
        start = span.open;
    }
    None
}

/// Whether every word of a bracket is generic: a tag, a filler word, a
/// number (a year, a size, `1080p`) or a short marker with its number.
fn is_generic(text: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .all(|word| {
            let lower = word.to_lowercase();
            tag_of(&lower).is_some()
                || language_of(&lower).is_some()
                || code_of(&lower).is_some()
                || FILLER_WORDS.contains(&lower.as_str())
                || lower.starts_with(|c: char| c.is_ascii_digit())
                || ["v", "c", "vol", "ch"].iter().any(|m| {
                    lower
                        .strip_prefix(m)
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                })
        })
}

fn tag_of(lower: &str) -> Option<Tag> {
    TAG_WORDS
        .iter()
        .find(|(word, _)| *word == lower)
        .map(|(_, tag)| *tag)
}

fn language_of(lower: &str) -> Option<Language> {
    LANGUAGE_WORDS
        .iter()
        .find(|(word, _)| *word == lower)
        .map(|(_, language)| *language)
}

fn code_of(lower: &str) -> Option<Language> {
    LANGUAGE_CODES
        .iter()
        .find(|(code, _)| *code == lower)
        .map(|(_, language)| *language)
}

/// Whitespace collapsed and trimmed; None when nothing is left.
pub(crate) fn clean(chars: &[char]) -> Option<String> {
    let text: String = chars.iter().collect();
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!joined.is_empty()).then_some(joined)
}

/// A word: a run of letters, in lowercase, and where it starts.
struct Word {
    text: String,
    start: usize,
    /// Whether `+` or `&` follows this word before the next one.
    joined_by_plus: bool,
}

/// The words of the name. A number between two words also joins them
/// for `+`: in `v01-05 + Extras`, `Extras` follows a `+`.
fn words(chars: &[char]) -> Vec<Word> {
    let mut words: Vec<Word> = Vec::new();
    let mut plus_pending = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_alphabetic() {
            let start = i;
            while i < chars.len() && chars[i].is_alphabetic() {
                i += 1;
            }
            if plus_pending && let Some(last) = words.last_mut() {
                last.joined_by_plus = true;
            }
            plus_pending = false;
            words.push(Word {
                text: chars[start..i].iter().collect::<String>().to_lowercase(),
                start,
                joined_by_plus: false,
            });
            continue;
        }
        if matches!(c, '+' | '&') {
            plus_pending = true;
        }
        i += 1;
    }
    words
}

/// The name as a string with plural unit words (`Vols.`, `Chapters`)
/// rewritten to markers [`manga`] reads, padded with spaces in front so
/// that the string has as many chars as `chars`.
fn rewrite_plurals(chars: &[char]) -> String {
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    'outer: while i < chars.len() {
        let at_start = i == 0 || !chars[i - 1].is_alphabetic();
        if at_start {
            for (plural, marker) in PLURALS {
                let len = plural.chars().count();
                let matches = chars.len() >= i + len
                    && chars[i..i + len]
                        .iter()
                        .zip(plural.chars())
                        .all(|(c, p)| c.to_ascii_lowercase() == p)
                    && !chars.get(i + len).is_some_and(|c| c.is_alphabetic());
                if matches {
                    // Padded in front, so every char keeps its index.
                    let pad = len - marker.len();
                    out.extend(std::iter::repeat_n(' ', pad));
                    out.push_str(marker);
                    i += len;
                    continue 'outer;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_keeps_char_boundaries() {
        assert_eq!(cut("abc", 10), "abc");
        assert_eq!(cut("aé", 2), "a");
        assert_eq!(cut("éé", 3), "é");
        assert_eq!(cut("", 0), "");
    }

    #[test]
    fn brackets_are_top_level_and_balanced() {
        let chars: Vec<char> = "[a (b)] c (d)".chars().collect();
        assert_eq!(
            brackets(&chars),
            vec![
                Span { open: 0, close: 6 },
                Span {
                    open: 10,
                    close: 12
                }
            ]
        );
        let unbalanced: Vec<char> = "[a (b] c".chars().collect();
        assert_eq!(brackets(&unbalanced), Vec::new());
        let stray: Vec<char> = "a) [b]".chars().collect();
        assert_eq!(brackets(&stray), Vec::new());
    }

    #[test]
    fn generic_brackets() {
        assert!(is_generic("Digital"));
        assert!(is_generic("2021, 1080p, 1.2 GB"));
        assert!(is_generic("v01-05 + Extras"));
        assert!(is_generic("Colour HQ"));
        assert!(!is_generic("Group A"));
        assert!(!is_generic("Digital Group"));
    }

    #[test]
    fn plurals_become_markers() {
        let chars: Vec<char> = "Vols. 1-3, chapters 4-6, Volumesque".chars().collect();
        let rewritten = rewrite_plurals(&chars);
        assert_eq!(rewritten, " Vol. 1-3,       Ch 4-6, Volumesque");
        assert_eq!(rewritten.chars().count(), chars.len());
    }
}
