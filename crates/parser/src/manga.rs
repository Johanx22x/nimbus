// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Volume and chapter numbers from manga file and folder names.
//!
//! Pure functions, no I/O. Names are matched in a normalised form:
//! full-width digits and letters become ASCII, underscores become spaces,
//! and anything in brackets (`[…]`, `(…)`, `{…}`, `【…】`) is ignored for
//! numbers, because it usually holds a year, a source tag or a resolution.

use std::fmt;

/// A chapter or volume number such as `12` or `12.5`, to three decimals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Number {
    /// The whole part.
    pub whole: u32,
    /// The fractional part in thousandths: `12.5` has 500.
    pub thousandths: u16,
}

impl Number {
    /// A whole number.
    #[must_use]
    pub const fn whole(whole: u32) -> Self {
        Self {
            whole,
            thousandths: 0,
        }
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.thousandths == 0 {
            return write!(f, "{}", self.whole);
        }
        let fraction = format!("{:03}", self.thousandths);
        write!(f, "{}.{}", self.whole, fraction.trim_end_matches('0'))
    }
}

/// A single number or an inclusive range such as `c001-010`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NumberRange {
    /// The first number.
    pub start: Number,
    /// The last number; equal to `start` for a single number.
    pub end: Number,
}

impl NumberRange {
    /// A range of one number.
    #[must_use]
    pub const fn single(number: Number) -> Self {
        Self {
            start: number,
            end: number,
        }
    }

    /// Whether the range covers more than one number.
    #[must_use]
    pub fn is_range(&self) -> bool {
        self.start != self.end
    }
}

/// How sure the parser is of a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Confidence {
    /// A bare number among other bare numbers: a guess.
    Low,
    /// A short marker (`v1`, `c5`, `#12`), kanji numerals before `巻`
    /// without `第`, the only bare number in the name, or a number placed
    /// by its siblings in a group.
    Medium,
    /// A word marker (`Vol.`, `Chapter`), a zero-padded short marker
    /// (`v01`, `c001`), or a Japanese marker (`第1巻`, `12話`).
    High,
}

/// A number and how sure the parser is of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Parsed {
    /// The number or range.
    pub range: NumberRange,
    /// The parser's confidence.
    pub confidence: Confidence,
}

/// What a file holds, beyond its numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Kind {
    /// A regular volume or chapter.
    #[default]
    Regular,
    /// Extra material: omake, bonus chapters, side stories.
    Extra,
    /// A special or one-shot.
    Special,
}

/// What a manga file or folder name says.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MangaName {
    /// The text before the first number, cleaned: usually the series.
    pub title: Option<String>,
    /// The volume, from a volume marker.
    pub volume: Option<Parsed>,
    /// The chapter, from a chapter marker.
    pub chapter: Option<Parsed>,
    /// A number with no marker, when the name has no volume or chapter
    /// marker at all. Whether it is a volume or a chapter is unknown;
    /// [`parse_group`] decides it from the siblings when it can.
    pub unmarked: Option<Parsed>,
    /// Regular, extra or special.
    pub kind: Kind,
}

/// File extensions stripped before parsing, in lowercase.
const EXTENSIONS: &[&str] = &[
    "cbz", "cbr", "cb7", "cbt", "zip", "rar", "7z", "tar", "epub", "pdf",
];

/// Parses one file or folder name.
///
/// ```
/// use parser::manga::{parse_name, Confidence, Number};
/// let name = parse_name("Lantern Atlas v03 c012.5.cbz");
/// assert_eq!(name.title.as_deref(), Some("Lantern Atlas"));
/// assert_eq!(name.volume.unwrap().range.start, Number::whole(3));
/// let chapter = name.chapter.unwrap();
/// assert_eq!(chapter.range.start.to_string(), "12.5");
/// assert_eq!(chapter.confidence, Confidence::High);
/// ```
#[must_use]
pub fn parse_name(name: &str) -> MangaName {
    parse_with_end(name).0
}

/// Where the title of a name ends: at its first number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TitleEnd {
    /// At a volume or chapter marker (`v01`, `Vol. 1`, `第1巻`), this
    /// many chars in.
    Marker(usize),
    /// At a number with no marker, this many chars in.
    Bare(usize),
}

impl TitleEnd {
    pub(crate) fn at(self) -> usize {
        match self {
            Self::Marker(at) | Self::Bare(at) => at,
        }
    }
}

/// [`parse_name`], and where its title ends, counted in chars of `name`
/// without its extension.
pub(crate) fn parse_with_end(name: &str) -> (MangaName, Option<TitleEnd>) {
    let text = Text::new(strip_extension(name));
    let mut found = Found::default();
    scan_japanese(&text, &mut found);
    scan_latin(&text, &mut found);

    let mut result = MangaName {
        volume: found.volume,
        chapter: found.chapter,
        ..MangaName::default()
    };
    let mut end = found.first.map(TitleEnd::Marker);
    if result.volume.is_none()
        && result.chapter.is_none()
        && let Some((at, parsed)) = bare_number(&text)
    {
        result.unmarked = Some(parsed);
        end = Some(TitleEnd::Bare(at));
    }
    let title_end = end.map_or(text.chars.len(), TitleEnd::at);
    result.title = clean_title(&text.chars[..title_end], &text.masked[..title_end]);
    result.kind = kind_of(&text, end.map(TitleEnd::at));
    (result, end)
}

/// Parses the files or folders found in one series folder together.
///
/// The series folder's name is stripped from each name first, so numbers
/// in the series title are not taken for chapters; when the names do not
/// start with it, their common prefix is stripped instead. Then a name
/// with only an unmarked number takes the unit its siblings use: in
/// `Series v01`, `Series 02`, the second is volume 2. Unmarked numbers that
/// are all distinct are raised from low to medium confidence.
///
/// The results are in the order of `names`.
///
/// ```
/// use parser::manga::{parse_group, Number};
/// let names = ["Atlas 21 v01.cbz", "Atlas 21 02.cbz"];
/// let parsed = parse_group("Atlas 21", &names);
/// assert_eq!(parsed[1].volume.unwrap().range.start, Number::whole(2));
/// assert_eq!(parsed[1].title.as_deref(), Some("Atlas 21"));
/// ```
#[must_use]
pub fn parse_group(series_folder: &str, names: &[&str]) -> Vec<MangaName> {
    let series = Text::new(series_folder);
    let series_key: String = series
        .chars
        .iter()
        .zip(&series.masked)
        .filter(|(_, masked)| !**masked)
        .map(|(c, _)| c.to_ascii_lowercase())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let series_title = clean_title(&series.chars, &series.masked);

    let normalised: Vec<Vec<char>> = names
        .iter()
        .map(|n| Text::new(strip_extension(n)).chars)
        .collect();
    // The prefix must stop before the first marker of every name, or
    // `Vol. 01`, `Vol. 02` would lose their `Vol.`.
    let first_marker = normalised
        .iter()
        .filter_map(|chars| first_marker(&chars.iter().collect::<String>()))
        .min()
        .unwrap_or(usize::MAX);
    let common = common_prefix(&normalised, first_marker);

    let mut results: Vec<MangaName> = normalised
        .iter()
        .map(|chars| {
            let lower: String = chars.iter().map(char::to_ascii_lowercase).collect();
            let (strip, title) =
                if !series_key.is_empty() && starts_at_boundary(&lower, &series_key) {
                    (series_key.chars().count(), series_title.clone())
                } else if common > 0 {
                    let mask = vec![false; common];
                    (common, clean_title(&chars[..common], &mask))
                } else {
                    (0, None)
                };
            let rest: String = chars[strip..].iter().collect();
            let mut parsed = parse_name(&rest);
            if strip > 0 {
                parsed.title = title;
            }
            // The kind comes from the whole name: once the series is
            // stripped, `Paper Lantern Extras` would start with its keyword.
            parsed.kind = parse_name(&chars.iter().collect::<String>()).kind;
            parsed
        })
        .collect();

    let explicit_volume = results.iter().any(|r| r.volume.is_some());
    let explicit_chapter = results.iter().any(|r| r.chapter.is_some());
    for result in &mut results {
        let Some(unmarked) = result.unmarked else {
            continue;
        };
        let promoted = Parsed {
            confidence: Confidence::Medium,
            ..unmarked
        };
        match (explicit_volume, explicit_chapter) {
            (true, false) => {
                result.volume = Some(promoted);
                result.unmarked = None;
            }
            (false, true) => {
                result.chapter = Some(promoted);
                result.unmarked = None;
            }
            _ => {}
        }
    }

    let unmarked: Vec<NumberRange> = results
        .iter()
        .filter_map(|r| r.unmarked.map(|p| p.range))
        .collect();
    let all_unmarked = unmarked.len() == results.len() && results.len() > 1;
    let distinct = unmarked
        .iter()
        .enumerate()
        .all(|(i, a)| unmarked[i + 1..].iter().all(|b| b != a));
    if all_unmarked && distinct {
        for result in &mut results {
            if let Some(parsed) = &mut result.unmarked {
                parsed.confidence = parsed.confidence.max(Confidence::Medium);
            }
        }
    }
    results
}

/// The normalised name, with the bracketed parts marked.
struct Text {
    chars: Vec<char>,
    masked: Vec<bool>,
}

impl Text {
    fn new(name: &str) -> Self {
        let chars: Vec<char> = name.chars().map(normalise_char).collect();
        let mut masked = vec![false; chars.len()];
        let mut stack: Vec<char> = Vec::new();
        for (i, &c) in chars.iter().enumerate() {
            if let Some(close) = closing(c) {
                stack.push(close);
            }
            masked[i] = !stack.is_empty();
            if stack.last() == Some(&c) {
                stack.pop();
            }
        }
        // An unclosed bracket masks nothing: it is more likely a typo.
        if !stack.is_empty() {
            masked.fill(false);
        }
        Self { chars, masked }
    }

    fn get(&self, i: usize) -> Option<char> {
        self.chars.get(i).copied()
    }

    /// The char at `i`, if it is outside brackets.
    fn open(&self, i: usize) -> Option<char> {
        if *self.masked.get(i)? {
            None
        } else {
            self.get(i)
        }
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

fn normalise_char(c: char) -> char {
    match c {
        '_' | '\u{3000}' => ' ',
        // Full-width ASCII block (digits, letters, punctuation).
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(u32::from(c) - 0xfee0).unwrap_or(c),
        '〜' | '–' | '—' => '-',
        _ => c,
    }
}

/// `name` without a trailing extension [`parse_name`] knows (`.cbz`,
/// `.epub`, ...).
pub(crate) fn strip_extension(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty() && EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) =>
        {
            stem
        }
        _ => name,
    }
}

/// Numbers found so far, and where the first one starts.
#[derive(Default)]
struct Found {
    volume: Option<Parsed>,
    chapter: Option<Parsed>,
    first: Option<usize>,
    /// Char ranges already used by a marker.
    used: Vec<(usize, usize)>,
}

impl Found {
    fn add(&mut self, unit: Unit, parsed: Parsed, span: (usize, usize)) {
        let slot = match unit {
            Unit::Volume => &mut self.volume,
            Unit::Chapter => &mut self.chapter,
        };
        if slot.is_some() {
            return;
        }
        *slot = Some(parsed);
        self.first = Some(self.first.map_or(span.0, |f| f.min(span.0)));
        self.used.push(span);
    }

    fn is_used(&self, i: usize) -> bool {
        self.used.iter().any(|&(a, b)| (a..b).contains(&i))
    }
}

#[derive(Clone, Copy)]
enum Unit {
    Volume,
    Chapter,
}

/// Reads a decimal number at `i`: digits, then optionally `.` and digits.
/// Returns the number and the index after it.
fn read_number(text: &Text, i: usize) -> Option<(Number, usize)> {
    let mut j = i;
    let mut whole: u32 = 0;
    while let Some(c) = text.open(j).filter(char::is_ascii_digit) {
        whole = whole.checked_mul(10)?.checked_add(c.to_digit(10)?)?;
        j += 1;
    }
    if j == i {
        return None;
    }
    let mut thousandths: u16 = 0;
    if text.open(j) == Some('.') && text.open(j + 1).is_some_and(|c| c.is_ascii_digit()) {
        let mut k = j + 1;
        let mut scale: u16 = 100;
        while let Some(c) = text.open(k).filter(char::is_ascii_digit) {
            // Digits past the third are dropped.
            if let Some(d) = c.to_digit(10).and_then(|d| u16::try_from(d).ok()) {
                thousandths += d * scale;
            }
            scale /= 10;
            k += 1;
        }
        j = k;
    }
    Some((Number { whole, thousandths }, j))
}

/// Reads `-` or `~`, an optional repeated marker, then the end of a range.
/// Spaces around the dash are allowed only after a marker: in a bare
/// `Title 9 - 014` the dash is a separator. Returns the end and the index
/// after it.
fn read_range_end(text: &Text, i: usize, start: Number, marker: &str) -> Option<(Number, usize)> {
    let spaced = |j: usize| {
        if marker.is_empty() {
            j
        } else {
            skip_spaces(text, j)
        }
    };
    let mut j = spaced(i);
    if !matches!(text.open(j), Some('-' | '~')) {
        return None;
    }
    j = spaced(j + 1);
    if !marker.is_empty() && lower_at(text, j, marker) {
        j += marker.chars().count();
        if text.open(j) == Some('.') {
            j += 1;
        }
        j = skip_spaces(text, j);
    }
    let (end, after) = read_number(text, j)?;
    (end > start).then_some((end, after))
}

fn skip_spaces(text: &Text, mut i: usize) -> usize {
    while text.open(i) == Some(' ') {
        i += 1;
    }
    i
}

fn lower_at(text: &Text, i: usize, word: &str) -> bool {
    word.chars().enumerate().all(|(k, w)| {
        text.open(i + k)
            .is_some_and(|c| c.to_ascii_lowercase() == w)
    })
}

/// Latin markers, longest first so `vol` wins over `v`.
const MARKERS: &[(&str, Unit, bool)] = &[
    ("volume", Unit::Volume, true),
    ("vol", Unit::Volume, true),
    ("v", Unit::Volume, false),
    ("chapter", Unit::Chapter, true),
    ("chap", Unit::Chapter, true),
    ("ch", Unit::Chapter, true),
    ("c", Unit::Chapter, false),
    ("#", Unit::Chapter, false),
];

fn scan_latin(text: &Text, found: &mut Found) {
    let mut i = 0;
    while i < text.chars.len() {
        if found.is_used(i) || !at_word_start(text, i) {
            i += 1;
            continue;
        }
        let Some((marker, unit, word)) = MARKERS
            .iter()
            .copied()
            .find(|(m, _, _)| lower_at(text, i, m))
        else {
            i += 1;
            continue;
        };
        let mut j = i + marker.chars().count();
        if word {
            if text.open(j) == Some('.') {
                j += 1;
            }
            j = skip_spaces(text, j);
        }
        let Some((start, mut after)) = read_number(text, j) else {
            i += 1;
            continue;
        };
        if !ends_cleanly(text, after) {
            i += 1;
            continue;
        }
        let mut range = NumberRange::single(start);
        if let Some((end, range_after)) =
            read_range_end(text, after, start, marker).filter(|&(_, a)| ends_cleanly(text, a))
        {
            range.end = end;
            after = range_after;
        }
        let padded = text.open(j) == Some('0') && after > j + 1;
        let confidence = if word || (marker != "#" && padded) {
            Confidence::High
        } else {
            Confidence::Medium
        };
        found.add(unit, Parsed { range, confidence }, (i, after));
        i = after;
    }
}

/// A marker starts a word: the previous char is not an ASCII letter.
fn at_word_start(text: &Text, i: usize) -> bool {
    text.open(i).is_some() && (i == 0 || !text.get(i - 1).is_some_and(|c| c.is_ascii_alphabetic()))
}

/// A number ends cleanly when the next char is not a letter, or starts
/// another marker as in `v01c003`.
fn ends_cleanly(text: &Text, i: usize) -> bool {
    match text.get(i) {
        Some(c) if c.is_ascii_alphabetic() => MARKERS
            .iter()
            .any(|(m, _, _)| lower_at(text, i, m) && marker_has_number(text, i, m)),
        _ => true,
    }
}

fn marker_has_number(text: &Text, i: usize, marker: &str) -> bool {
    let mut j = i + marker.chars().count();
    if text.open(j) == Some('.') {
        j += 1;
    }
    text.open(skip_spaces(text, j))
        .is_some_and(|c| c.is_ascii_digit())
}

/// Japanese markers: `第1巻`, `1巻`, `第12話`, `第3章`, `12回`, with ASCII
/// or kanji numerals. Kanji numerals need `第`, except before `巻`, where
/// they give medium confidence.
fn scan_japanese(text: &Text, found: &mut Found) {
    let mut i = 0;
    while i < text.chars.len() {
        let start = i;
        let prefixed = text.open(i) == Some('第');
        let j = if prefixed { i + 1 } else { i };
        let ascii = read_number(text, j);
        let kanji = ascii.is_none();
        let Some((first, mut after)) = ascii.or_else(|| read_kanji(text, j)) else {
            i += 1;
            continue;
        };
        let mut range = NumberRange::single(first);
        if matches!(text.open(after), Some('-' | '~'))
            && let Some((end, a)) =
                read_number(text, after + 1).or_else(|| read_kanji(text, after + 1))
            && end > first
        {
            range.end = end;
            after = a;
        }
        // Kanji numerals are ordinary words too (もう一回, "once more"), so
        // without 第 they count only before 巻, and with less confidence.
        let (unit, confidence) = match (text.open(after), prefixed || !kanji) {
            (Some('巻'), true) => (Unit::Volume, Confidence::High),
            (Some('巻'), false) => (Unit::Volume, Confidence::Medium),
            (Some('話' | '章' | '回'), true) => (Unit::Chapter, Confidence::High),
            _ => {
                i += 1;
                continue;
            }
        };
        found.add(unit, Parsed { range, confidence }, (start, after + 1));
        i = after + 1;
    }
}

/// Reads kanji numerals below 10000, such as `十二` or `二〇`.
fn read_kanji(text: &Text, i: usize) -> Option<(Number, usize)> {
    let digit = |c: char| "〇一二三四五六七八九".chars().position(|d| d == c);
    let mut j = i;
    let (mut total, mut current, mut positional) = (0u32, 0u32, true);
    let mut any = false;
    while let Some(c) = text.open(j) {
        if let Some(d) = digit(c).and_then(|d| u32::try_from(d).ok()) {
            current = if positional { current * 10 + d } else { d };
        } else if let Some(scale) = match c {
            '十' => Some(10),
            '百' => Some(100),
            '千' => Some(1000),
            _ => None,
        } {
            if positional && any && current >= 10 {
                // Mixed forms like `二〇十` are not numbers.
                return None;
            }
            positional = false;
            total += current.max(1) * scale;
            current = 0;
        } else {
            break;
        }
        any = true;
        j += 1;
        if total + current >= 10_000 {
            return None;
        }
    }
    any.then_some((Number::whole(total + current), j))
}

/// The last bare number outside brackets and markers, with a range when
/// one follows. Medium confidence when it is the only one, low otherwise.
fn bare_number(text: &Text) -> Option<(usize, Parsed)> {
    let mut candidates: Vec<(usize, NumberRange)> = Vec::new();
    let mut i = 0;
    while i < text.chars.len() {
        let starts_word = i == 0 || !text.get(i - 1).is_some_and(char::is_alphanumeric);
        if !starts_word || text.open(i).is_none_or(|c| !c.is_ascii_digit()) {
            i += 1;
            continue;
        }
        let Some((start, mut after)) = read_number(text, i) else {
            // Too many digits for a number: skip the run.
            while text.get(i).is_some_and(|c| c.is_ascii_digit()) {
                i += 1;
            }
            continue;
        };
        if text.get(after).is_some_and(char::is_alphabetic) {
            i = after;
            continue;
        }
        let mut range = NumberRange::single(start);
        if let Some((end, a)) = read_range_end(text, after, start, "") {
            range.end = end;
            after = a;
        }
        candidates.push((i, range));
        i = after;
    }
    let confidence = if candidates.len() == 1 {
        Confidence::Medium
    } else {
        Confidence::Low
    };
    candidates
        .pop()
        .map(|(at, range)| (at, Parsed { range, confidence }))
}

/// Extra and special keywords, as whole words in lowercase.
pub(crate) const KINDS: &[(&str, Kind)] = &[
    ("extras", Kind::Extra),
    ("extra", Kind::Extra),
    ("omake", Kind::Extra),
    ("bonus", Kind::Extra),
    ("side story", Kind::Extra),
    ("sidestory", Kind::Extra),
    ("specials", Kind::Special),
    ("special", Kind::Special),
    ("sp", Kind::Special),
    ("oneshot", Kind::Special),
    ("one-shot", Kind::Special),
    ("one shot", Kind::Special),
];

/// Japanese kind markers, matched anywhere.
pub(crate) const KINDS_JA: &[(&str, Kind)] = &[
    ("番外編", Kind::Extra),
    ("おまけ", Kind::Extra),
    ("特別編", Kind::Special),
    ("読切", Kind::Special),
    ("読み切り", Kind::Special),
];

/// The kind from keywords.
///
/// Japanese markers count anywhere. A Latin keyword counts after the
/// title (`Paper Lantern v02 Extra`), in brackets, or as the last words
/// of the title right before its number (`Paper Lantern - Omake 01`,
/// `Side Story c01`), but not elsewhere in the title: in `The Extra Mile
/// v01` it is part of the name, as a tag word there would be. A name with
/// no number is all title: there a keyword counts unless it is the first
/// word of a longer name (`Special Courier` is regular), and a name that
/// is only the keyword (`Extras`) is that kind.
fn kind_of(text: &Text, title_end: Option<usize>) -> Kind {
    let whole: String = text.chars.iter().collect();
    for (word, kind) in KINDS_JA {
        if whole.contains(word) {
            return *kind;
        }
    }
    let words = kind_words(&text.chars);
    let before = title_end.map_or(words.len(), |end| {
        words.iter().take_while(|w| w.start < end).count()
    });
    for k in 0..words.len() {
        let Some((kind, len)) = keyword_at(&words, k) else {
            continue;
        };
        let counts = if title_end.is_none() {
            k > 0 || words.len() == len
        } else {
            k >= before || text.masked[words[k].start] || (k > 0 && k + len == before)
        };
        if counts {
            return kind;
        }
    }
    Kind::Regular
}

/// A run of letters, digits and hyphens, in ASCII lowercase, and where it
/// starts.
struct KindWord {
    text: String,
    start: usize,
}

fn kind_words(chars: &[char]) -> Vec<KindWord> {
    let mut words = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_alphanumeric() || chars[i] == '-' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '-') {
                i += 1;
            }
            let text: String = chars[start..i]
                .iter()
                .map(char::to_ascii_lowercase)
                .collect();
            // A lone hyphen is a separator, not a word.
            if text.chars().any(|c| c != '-') {
                words.push(KindWord { text, start });
            }
        } else {
            i += 1;
        }
    }
    words
}

/// The keyword starting at word `k`, and how many words it spans.
fn keyword_at(words: &[KindWord], k: usize) -> Option<(Kind, usize)> {
    KINDS.iter().find_map(|(keyword, kind)| {
        let parts: Vec<&str> = keyword.split(' ').collect();
        let matches = words.len() >= k + parts.len()
            && words[k..k + parts.len()]
                .iter()
                .zip(&parts)
                .all(|(w, p)| w.text == *p);
        matches.then_some((*kind, parts.len()))
    })
}

/// Trims separators and collapses spaces; brackets are left out. None
/// when nothing is left.
fn clean_title(chars: &[char], masked: &[bool]) -> Option<String> {
    let kept: String = chars
        .iter()
        .zip(masked)
        .filter(|(_, m)| !**m)
        .map(|(c, _)| *c)
        .collect();
    let collapsed = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c: char| c.is_whitespace() || "-–.,:;#~".contains(c));
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Where the first volume or chapter marker of `name` starts, in chars.
fn first_marker(name: &str) -> Option<usize> {
    let text = Text::new(name);
    let mut found = Found::default();
    scan_japanese(&text, &mut found);
    scan_latin(&text, &mut found);
    found.first
}

/// Whether `lower` starts with `key` followed by a non-letter or its end.
fn starts_at_boundary(lower: &str, key: &str) -> bool {
    lower.starts_with(key)
        && !lower[key.len()..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric)
}

/// Length in chars of the prefix all names share, cut back to a separator
/// so it never ends inside a word or a number, and so every name keeps a
/// digit after it. It is at most `limit` long. Zero for fewer than two
/// names.
fn common_prefix(names: &[Vec<char>], limit: usize) -> usize {
    let [first, rest @ ..] = names else {
        return 0;
    };
    if rest.is_empty() {
        return 0;
    }
    let mut len = first.len().min(limit);
    for name in rest {
        len = len.min(
            first
                .iter()
                .zip(name)
                .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
                .count(),
        );
    }
    // Cut back to a separator, then further while stripping would leave
    // some name without a digit: the prefix must not eat the numbers.
    loop {
        while len > 0 && !matches!(first[len - 1], ' ' | '-' | '.' | ',') {
            len -= 1;
        }
        if len == 0
            || names
                .iter()
                .all(|n| n.len() > len && n[len..].iter().any(char::is_ascii_digit))
        {
            return len;
        }
        len -= 1;
    }
}
