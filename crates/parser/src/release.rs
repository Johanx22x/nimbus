// SPDX-FileCopyrightText: 2026 The Teno contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Manga release names, as feed items carry them (ADR 0021).
//!
//! A release name is a file name with more around it: a group in brackets
//! at either end, generic tags such as `(Digital)` or `Complete`, and
//! volume or chapter ranges. [`parse`] reads all of it. Numbers, the
//! title and the kind come from [`crate::manga`]; this module adds the
//! group, the tags and the release-level cleanup around them.
//!
//! Names come from feeds the user added and are untrusted: input is cut
//! to [`MAX_INPUT`] bytes, control, bidi and zero-width characters are
//! dropped, and every step is linear in the input. The group is opaque
//! text for display only: it is never compared with a list in code.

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
    let mut chars = sanitise(cut(name, MAX_INPUT));
    let spans = brackets(&chars);

    let group = group_span(&chars, &spans).and_then(|span| {
        let text = clean(&chars[span.inner()]);
        // The group is not part of the name any more: blank it so that
        // neither the title nor the kind can see it.
        chars[span.open..=span.close].fill(' ');
        text
    });

    let mut tags = Vec::new();
    let mut added_extras = false;
    let words = words(&chars);
    let mut bracketed = vec![false; chars.len()];
    for span in &spans {
        bracketed[span.open..=span.close].fill(true);
    }
    let first_digit = chars
        .iter()
        .zip(&bracketed)
        .position(|(c, inside)| c.is_ascii_digit() && !inside);
    for (k, word) in words.iter().enumerate() {
        let Some(tag) = tag_of(&word.text) else {
            continue;
        };
        // Outside brackets a tag word counts only after the first number:
        // before it, the word belongs to the title (`The Complete Atlas`).
        if !bracketed[word.start] && first_digit.is_none_or(|d| word.start < d) {
            continue;
        }
        if tag == Tag::Extras && k > 0 && words[k - 1].joined_by_plus {
            added_extras = true;
        }
        tags.push(tag);
    }
    tags.sort_unstable();
    tags.dedup();

    let core = rewrite_plurals(&chars);
    let parsed = manga::parse_name(core.trim());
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
    }
}

/// `name` cut to at most `max` bytes, at a character boundary.
fn cut(name: &str, max: usize) -> &str {
    if name.len() <= max {
        return name;
    }
    let mut end = max;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// The name as chars, with control, bidi and zero-width characters
/// replaced by spaces, and full-width ASCII and underscores mapped as
/// [`manga`] maps them, so bracket positions agree with its own.
fn sanitise(name: &str) -> Vec<char> {
    name.chars()
        .map(|c| match c {
            '_' | '\u{3000}' => ' ',
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(u32::from(c) - 0xfee0).unwrap_or(c),
            c if is_invisible(c) => ' ',
            c => c,
        })
        .collect()
}

/// Control characters, bidi controls and zero-width characters: never
/// shown, and able to make text read in another order than it is stored.
fn is_invisible(c: char) -> bool {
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

/// A top-level bracketed part: the indices of its opening and closing
/// characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    open: usize,
    close: usize,
}

impl Span {
    fn inner(self) -> std::ops::Range<usize> {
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
fn brackets(chars: &[char]) -> Vec<Span> {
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

/// Whitespace collapsed and trimmed; None when nothing is left.
fn clean(chars: &[char]) -> Option<String> {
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
/// rewritten to markers [`manga`] reads.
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
        assert_eq!(rewrite_plurals(&chars), "Vol. 1-3, Ch 4-6, Volumesque");
    }
}
