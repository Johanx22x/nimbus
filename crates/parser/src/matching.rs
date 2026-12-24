// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Matching parsed release names to one tracker work (ADR 0021).
//!
//! [`Work::new`] normalises a work's titles once; [`Work::score`] then
//! scores each parsed manga [`ReleaseName`] against them and says why, as
//! a [`Match`], and [`Work::score_anime`] scores each parsed anime
//! [`crate::anime::AnimeRelease`] title, as an [`AnimeMatch`], with the
//! same rules and the anime ones under "Anime titles" below.
//! [`group_by_coverage`] groups matches by what they cover, for
//! the release picker, and [`Holdings::compare`] says which of a
//! release's volumes or chapters the library already has.
//!
//! # Scoring
//!
//! Titles are compared as word tokens after [`normalise`]: NFKC, case
//! folded, accents of Latin, Greek and Cyrillic letters dropped (`ō` is
//! `o`), punctuation and separators folded to spaces, other marks kept
//! in their word (Thai tone marks, Brahmic vowel signs), apostrophes
//! dropped, `&` read as `and`, ordinals (`2nd`), small roman numerals
//! (`II` to `IX`, without the ambiguous `I`, `V` and `X`) and
//! zero-padded numbers read as plain numbers, and each Han or kana
//! character taken as a word of its own, since those scripts use no
//! spaces (the kana middle dot `・` separates words). The score against
//! one title is:
//!
//! - `1.0` when the token lists are equal ([`TitleMatchKind::Exact`]);
//! - `0.95` when they are equal once a leading `the` is left out on
//!   either side (`Example Manga` against `The Example Manga`,
//!   [`TitleMatchKind::WithoutArticle`]);
//! - `0.9` when they hold the same words in another order
//!   ([`TitleMatchKind::Reordered`]);
//! - otherwise `0.9` times the Jaccard index of the two token multisets
//!   ([`TitleMatchKind::Partial`]). Tokens are whole words, so `Example`
//!   never matches inside `Examples`, and every extra or missing word
//!   lowers the score: a short title does not match every longer title
//!   that contains it (`Example Manga` against `Example Manga Gaiden`
//!   is 0.6, a weak match);
//! - at least `0.75` when the release title equals the part of a work
//!   title before its subtitle (`Example Manga` against `Example Manga:
//!   The Sequel`), or the other way round (`Example Manga: The Sequel`
//!   against `Example Manga`), a leading `the` aside
//!   ([`TitleMatchKind::BeforeSubtitle`]): a weak match, never a strong
//!   one, since either may be the first series;
//! - for the release title without the extra or special words that end
//!   it, when that scores better than the whole title
//!   ([`TitleMatchKind::WithKindWords`]): its score when those words
//!   only name the work's own extras (`Example Manga Omake`, the same
//!   as `Example Manga Omake v02`, whose parser title has no `Omake`),
//!   and at most `0.75` when one of them names a side story, special or
//!   one-shot (`Example Manga Side Story`), which is usually a work of
//!   its own, so a weak match at best.
//!
//! The best score over the work's titles is kept. At or above [`STRONG`]
//! the release is shown as a match, from [`WEAK`] up under "weak
//! matches", below it dropped. The user always picks: nothing is
//! downloaded on a score alone.
//!
//! # Anime titles
//!
//! An anime work's titles also get the forms [`Work::score_anime`] needs:
//! each title without the season, part, year and kind words at its end
//! (kept as [`TitleHints`], see [`title_hints`]), and that base respelled
//! ([`romanise`]). On top of the scores above, equal bases score `0.95`
//! ([`TitleMatchKind::WithoutMarkers`]), equal respelled bases `0.9`
//! ([`TitleMatchKind::Romanised`]), and a base equal to the other title
//! before its subtitle `0.85` when both name the same season, else
//! `0.75`; titles whose hints name different entries are capped at
//! `0.75` ([`TitleMatchKind::OtherEntry`]). The release's season hint is
//! kept for the episode matcher ([`AnimeMatch::season_hint`]): the title
//! scores the show, its numbers and the season chain place the episode.
//!
//! # Cost
//!
//! A work's titles are normalised once. Scoring and grouping 500 release
//! names against a work with 4 titles took 0.7 to 0.9 ms in a release
//! build on 2026-12-21, against a 5 ms budget: the ignored `timing` test
//! in `tests/matching.rs` measures it and checks the budget when run in a
//! release build. Parsing and scoring 500 anime release names against 10
//! titles took 5 ms on 2026-12-22 on a loaded machine, against the M3
//! budget of 10 ms (`anime_timing` in `tests/anime_matching.rs`).

use std::collections::{BTreeSet, HashMap};

use domain::library::MediaKind;
use domain::text::{is_invisible, is_modifier};
use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use icu_properties::props::{GeneralCategory, GeneralCategoryGroup};
use icu_properties::{CodePointMapData, CodePointMapDataBorrowed};

use crate::manga::{KINDS, KINDS_JA, Kind, Number, NumberRange};
use crate::release::{MAX_INPUT, ReleaseName, Tag};

mod anime;

pub use anime::{AnimeMatch, HintSource, Marker, SeasonHint, TitleHints, romanise, title_hints};

/// Lowest score shown as a match.
pub const STRONG: f32 = 0.8;

/// Lowest score shown at all, under "weak matches".
pub const WEAK: f32 = 0.5;

/// Score of the same words in another order.
const REORDERED: f32 = 0.9;

/// Floor of a release title equal to a work title before its subtitle,
/// and cap of a release title without its trailing kind words.
const BEFORE_SUBTITLE: f32 = 0.75;

/// Score of the same words with a leading `the` on one side only.
const WITHOUT_ARTICLE: f32 = 0.95;

/// Kind words that name the work's own extras, like the extras tags of
/// [`crate::release`]: a release title that only adds these is the work.
/// The other kind words (side story, special, one-shot) usually name a
/// work of their own.
const EXTRAS_WORDS: &[&str] = &["extras", "extra", "omake", "bonus", "おまけ"];

const NFKC: ComposingNormalizerBorrowed<'static> = ComposingNormalizerBorrowed::new_nfkc();
const NFKD: DecomposingNormalizerBorrowed<'static> = DecomposingNormalizerBorrowed::new_nfkd();
const CATEGORY: CodePointMapDataBorrowed<'static, GeneralCategory> =
    CodePointMapData::<GeneralCategory>::new();

/// A work's titles as the tracker gives them; any may be missing.
#[derive(Debug, Clone, Copy, Default)]
pub struct Titles<'a> {
    /// The romanised title.
    pub romaji: Option<&'a str>,
    /// The English title.
    pub english: Option<&'a str>,
    /// The title in its original script.
    pub native: Option<&'a str>,
    /// Other names the tracker lists.
    pub synonyms: &'a [String],
}

/// Which of the work's titles a release matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TitleSource {
    /// The romanised title.
    Romaji,
    /// The English title.
    English,
    /// The native title.
    Native,
    /// The synonym at this index of [`Titles::synonyms`].
    Synonym(usize),
}

/// How a release title met the best of the work's titles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TitleMatchKind {
    /// The same words in the same order, after [`normalise`].
    Exact,
    /// The same words in another order.
    Reordered,
    /// The same words, with a leading `the` on one side only.
    WithoutArticle,
    /// One title equals the other before its subtitle.
    BeforeSubtitle,
    /// A work title followed by extra or special words: as good as the
    /// work title for extras, weak at best for the other kinds.
    WithKindWords,
    /// Anime: the same words once season, part, year and kind words are
    /// set aside (`Example Anime` against `Example Anime 2nd Season`).
    WithoutMarkers,
    /// Anime: the same words spelled another way (long vowels, `wo` and
    /// `o`, words joined or split).
    Romanised,
    /// Anime: titles that would match, but whose season, part, year or
    /// kind words name different entries; weak at best.
    OtherEntry,
    /// Some words in common.
    Partial,
    /// No word in common.
    Unrelated,
    /// The release name has no title, or the work has none.
    NoTitle,
    /// The release is not of the work's kind: a manga release against an
    /// anime work, or the other way round.
    UnsupportedKind,
}

/// The title part of a [`Match`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TitleMatch {
    /// How the titles met.
    pub kind: TitleMatchKind,
    /// The work title that scored best, when one scored above zero.
    pub source: Option<TitleSource>,
}

/// How a score is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Strength {
    /// Below [`WEAK`]: not shown.
    Dropped,
    /// From [`WEAK`] to below [`STRONG`]: under "weak matches".
    Weak,
    /// At or above [`STRONG`]: shown as a match.
    Strong,
}

impl Strength {
    /// The strength of `score`.
    #[must_use]
    pub fn of(score: f32) -> Self {
        if score >= STRONG {
            Self::Strong
        } else if score >= WEAK {
            Self::Weak
        } else {
            Self::Dropped
        }
    }
}

/// What a release covers: its volume, chapter and unmarked ranges as
/// parsed, and its kind. Two releases with equal coverage are offered as
/// alternatives of each other in the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Coverage {
    /// The volume range, from a volume marker.
    pub volumes: Option<NumberRange>,
    /// The chapter range, from a chapter marker.
    pub chapters: Option<NumberRange>,
    /// A range with no marker: volumes or chapters, unknown.
    pub unmarked: Option<NumberRange>,
    /// Regular, extra or special.
    pub kind: Kind,
}

impl Coverage {
    /// What `release` covers.
    #[must_use]
    pub fn of(release: &ReleaseName) -> Self {
        Self {
            volumes: release.volume.map(|p| p.range),
            chapters: release.chapter.map(|p| p.range),
            unmarked: release.unmarked.map(|p| p.range),
            kind: release.kind,
        }
    }

    /// Whether no number was found at all.
    #[must_use]
    pub fn is_unknown(&self) -> bool {
        self.volumes.is_none() && self.chapters.is_none() && self.unmarked.is_none()
    }
}

/// A release scored against a work, with the reasons for its score.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    /// The score, in `[0, 1]`.
    pub score: f32,
    /// How the score is shown.
    pub strength: Strength,
    /// How the title matched.
    pub title: TitleMatch,
    /// What the release covers.
    pub coverage: Coverage,
    /// The release's generic tags, sorted (extras among them).
    pub tags: Vec<Tag>,
}

impl Match {
    /// Whether the release carries extra material: an extra kind, or the
    /// [`Tag::Extras`] tag.
    #[must_use]
    pub fn has_extras(&self) -> bool {
        self.coverage.kind == Kind::Extra || self.tags.binary_search(&Tag::Extras).is_ok()
    }
}

/// One title of a work, normalised.
#[derive(Debug, Clone)]
struct Prepared {
    source: TitleSource,
    tokens: Vec<String>,
    /// The tokens before a subtitle separator, when the title has one.
    head: Option<Vec<String>>,
    /// The anime forms of the title, for an anime work only.
    anime: Option<anime::Form>,
}

/// A work's titles, normalised once for scoring many releases.
#[derive(Debug, Clone)]
pub struct Work {
    kind: MediaKind,
    titles: Vec<Prepared>,
    /// The extra and special keywords of [`crate::manga`], as tokens,
    /// each with whether it names the work's own extras.
    kind_words: Vec<(Vec<String>, bool)>,
}

impl Work {
    /// Prepares a work of `kind` with `titles`. Empty titles, and titles
    /// with no letter or digit, are left out.
    #[must_use]
    pub fn new(kind: MediaKind, titles: Titles<'_>) -> Self {
        let named = [
            (TitleSource::Romaji, titles.romaji),
            (TitleSource::English, titles.english),
            (TitleSource::Native, titles.native),
        ]
        .into_iter()
        .chain(
            titles
                .synonyms
                .iter()
                .enumerate()
                .map(|(i, s)| (TitleSource::Synonym(i), Some(s.as_str()))),
        );
        let mut prepared = Vec::new();
        for (source, title) in named {
            let Some(title) = title else { continue };
            let title = cut(title, MAX_INPUT);
            let words = tokens(title);
            if words.is_empty() {
                continue;
            }
            let head = head_tokens(title, &words);
            let anime =
                (kind == MediaKind::Anime).then(|| anime::Form::new(&words, head.as_deref()));
            prepared.push(Prepared {
                source,
                tokens: words,
                head,
                anime,
            });
        }
        let kind_words = KINDS
            .iter()
            .chain(KINDS_JA)
            .map(|(word, _)| (tokens(word), EXTRAS_WORDS.contains(word)))
            .collect();
        Self {
            kind,
            titles: prepared,
            kind_words,
        }
    }

    /// Scores `release` against the work's titles and keeps the best.
    #[must_use]
    pub fn score(&self, release: &ReleaseName) -> Match {
        let (score, title) = self.title_score(release.title.as_deref());
        Match {
            score,
            strength: Strength::of(score),
            title,
            coverage: Coverage::of(release),
            tags: release.tags.clone(),
        }
    }

    fn title_score(&self, release: Option<&str>) -> (f32, TitleMatch) {
        let none = |kind| TitleMatch { kind, source: None };
        if self.kind != MediaKind::Manga {
            return (0.0, none(TitleMatchKind::UnsupportedKind));
        }
        let release = release.map_or_default(|r| cut(r, MAX_INPUT));
        let words = tokens(release);
        if words.is_empty() || self.titles.is_empty() {
            return (0.0, none(TitleMatchKind::NoTitle));
        }
        let head = head_tokens(release, &words);
        let bare = self.without_kind_words(&words);
        let mut best = (0.0, none(TitleMatchKind::Unrelated));
        for title in &self.titles {
            let (mut score, mut kind) = compare(&words, head.as_deref(), title);
            if let Some((bare, capped)) = bare {
                let (s, _) = compare(bare, None, title);
                let s = if capped { s.min(BEFORE_SUBTITLE) } else { s };
                if s > score {
                    (score, kind) = (s, TitleMatchKind::WithKindWords);
                }
            }
            // Strictly greater: on a tie, the earlier title is kept.
            if score > best.0 {
                best = (
                    score,
                    TitleMatch {
                        kind,
                        source: Some(title.source),
                    },
                );
            }
        }
        best
    }
}

impl Work {
    /// `release` without the kind words that end it, when it has some and
    /// other words are left, and whether any of them was other than an
    /// extras word (so the score is capped).
    fn without_kind_words<'r>(&self, release: &'r [String]) -> Option<(&'r [String], bool)> {
        let mut end = release.len();
        let mut capped = false;
        'strip: loop {
            for (word, extras) in &self.kind_words {
                if !word.is_empty() && end > word.len() && release[..end].ends_with(word) {
                    end -= word.len();
                    capped |= !extras;
                    continue 'strip;
                }
            }
            break;
        }
        (end < release.len()).then(|| (&release[..end], capped))
    }
}

/// The score of release tokens, and the tokens before the release's
/// subtitle when it has one, against one prepared title.
fn compare(release: &[String], head: Option<&[String]>, title: &Prepared) -> (f32, TitleMatchKind) {
    compare_tokens(release, head, &title.tokens, title.head.as_deref())
}

/// The score of `release` tokens against `title` tokens, each with the
/// tokens before its subtitle when it has one. Symmetric in its sides.
fn compare_tokens(
    release: &[String],
    head: Option<&[String]>,
    title: &[String],
    title_head: Option<&[String]>,
) -> (f32, TitleMatchKind) {
    if release == title {
        return (1.0, TitleMatchKind::Exact);
    }
    if without_article(release) == without_article(title) {
        return (WITHOUT_ARTICLE, TitleMatchKind::WithoutArticle);
    }
    let j = jaccard(release, title);
    let (mut score, mut kind) = if j >= 1.0 {
        (REORDERED, TitleMatchKind::Reordered)
    } else if j > 0.0 {
        (REORDERED * j, TitleMatchKind::Partial)
    } else {
        (0.0, TitleMatchKind::Unrelated)
    };
    let same = |a: Option<&[String]>, b: &[String]| {
        a.is_some_and(|a| without_article(a) == without_article(b))
    };
    if (same(title_head, release) || same(head, title)) && score < BEFORE_SUBTITLE {
        score = BEFORE_SUBTITLE;
        kind = TitleMatchKind::BeforeSubtitle;
    }
    (score.clamp(0.0, 1.0), kind)
}

/// `tokens` without a leading `the`, when other words follow it.
fn without_article(tokens: &[String]) -> &[String] {
    match tokens {
        [first, rest @ ..] if first == "the" && !rest.is_empty() => rest,
        _ => tokens,
    }
}

/// The Jaccard index of two token multisets: shared count over total
/// count, each token counted as often as it appears.
fn jaccard(a: &[String], b: &[String]) -> f32 {
    let mut counts: HashMap<&str, (u32, u32)> = HashMap::new();
    for t in a {
        counts.entry(t).or_default().0 += 1;
    }
    for t in b {
        counts.entry(t).or_default().1 += 1;
    }
    let (mut shared, mut total) = (0u32, 0u32);
    for (x, y) in counts.values() {
        shared += x.min(y);
        total += x.max(y);
    }
    if total == 0 {
        return 0.0;
    }
    // Token counts are bounded by MAX_INPUT, so both fit an f32 exactly.
    #[allow(clippy::cast_precision_loss)]
    let ratio = shared as f32 / total as f32;
    ratio
}

/// `title` in the form titles are compared in: its tokens joined by
/// single spaces. See the module docs for what is folded.
///
/// ```
/// use parser::matching::normalise;
/// assert_eq!(normalise("ＥＸＡＭＰＬＥ  Manga: Part Ⅱ"), "example manga part 2");
/// assert_eq!(normalise("The Example's 2nd Story"), "the examples 2 story");
/// ```
#[must_use]
pub fn normalise(title: &str) -> String {
    tokens(cut(title, MAX_INPUT)).join(" ")
}

/// The tokens of `title` before its subtitle, when it has one and they
/// are fewer than its tokens `words`.
fn head_tokens(title: &str, words: &[String]) -> Option<Vec<String>> {
    subtitle_head(title)
        .map(tokens)
        .filter(|h| !h.is_empty() && h.len() < words.len())
}

/// The part of `title` before its first subtitle separator (`:`, ` - `,
/// `~` or a wave dash), when there is text on both sides.
fn subtitle_head(title: &str) -> Option<&str> {
    let at = [":", "\u{ff1a}", " - ", "~", "\u{301c}", "\u{ff5e}"]
        .iter()
        .filter_map(|sep| title.find(sep).map(|i| (i, sep.len())))
        .min()?;
    let (head, tail) = (&title[..at.0], &title[at.0 + at.1..]);
    let has_text = |s: &str| s.chars().any(char::is_alphanumeric);
    (has_text(head) && has_text(tail)).then_some(head)
}

/// The normalised tokens of `title`.
fn tokens(title: &str) -> Vec<String> {
    let folded = fold(title);
    let mut out = Vec::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut Vec<String>| {
        if !word.is_empty() {
            let word = std::mem::take(word);
            // Dropping a character between two marks can leave them out
            // of canonical order; NFKC puts them back, so that a second
            // pass gives the same tokens.
            let word = if word.is_ascii() {
                word
            } else {
                NFKC.normalize(&word).into_owned()
            };
            out.push(canonical(word));
        }
    };
    for c in folded.chars() {
        if is_invisible(c) || is_modifier(c) || is_apostrophe(c) || is_combining(c) {
            continue;
        }
        if GeneralCategoryGroup::Mark.contains(CATEGORY.get(c)) {
            // A vowel sign or tone mark is part of the word it is on
            // (Thai, Lao and Brahmic scripts); one with no word is dropped.
            if !word.is_empty() {
                word.push(c);
            }
            continue;
        }
        if is_unspaced_script(c) {
            flush(&mut word, &mut out);
            out.push(c.to_string());
        } else if c.is_alphanumeric() {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            if c == '&' {
                out.push("and".to_owned());
            }
        }
    }
    flush(&mut word, &mut out);
    out
}

/// NFKD, case folded (lower, upper, then lower case, so `ß` and `ẞ`
/// meet `ss`),
/// without the accents of [`is_combining`] (so `ō` meets `o`), then NFKC
/// to put the other marks back together (kana voicing, Hangul).
fn fold(title: &str) -> String {
    if title.is_ascii() {
        return title.to_ascii_lowercase();
    }
    // Lower case first too: `ẞ` lowercases to `ß`, which only upper then
    // lower case turns into `ss`, so a second pass would differ. Final
    // sigma depends on its neighbours, which a pass may change: it is
    // folded to `σ`, as Unicode case folding does.
    let folded: String = NFKD
        .normalize(title)
        .to_lowercase()
        .to_uppercase()
        .to_lowercase()
        .chars()
        .filter(|&c| !is_combining(c))
        .map(|c| if c == 'ς' { 'σ' } else { c })
        .collect();
    NFKC.normalize(&folded).into_owned()
}

/// One word in its canonical form: ordinals and padded numbers as plain
/// numbers, small roman numerals as digits.
fn canonical(word: String) -> String {
    let digits = word.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let (number, rest) = word.split_at(digits);
        if rest.is_empty() || (digits <= 4 && matches!(rest, "st" | "nd" | "rd" | "th")) {
            let trimmed = number.trim_start_matches('0');
            return if trimmed.is_empty() { "0" } else { trimmed }.to_owned();
        }
        return word;
    }
    let roman = match word.as_str() {
        "ii" => "2",
        "iii" => "3",
        "iv" => "4",
        "vi" => "6",
        "vii" => "7",
        "viii" => "8",
        "ix" => "9",
        _ => return word,
    };
    roman.to_owned()
}

fn is_apostrophe(c: char) -> bool {
    matches!(
        c,
        '\'' | '\u{2019}' | '\u{2018}' | '\u{02bc}' | '`' | '\u{00b4}'
    )
}

/// The combining accents of Latin, Greek and Cyrillic letters: dropped,
/// so accented and plain letters meet, and so the dot that `İ`
/// lowercases to does not split the word.
fn is_combining(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036f}'
            | '\u{1ab0}'..='\u{1aff}'
            | '\u{1dc0}'..='\u{1dff}'
            | '\u{20d0}'..='\u{20ff}'
            | '\u{fe20}'..='\u{fe2f}'
    )
}

/// Han and kana: scripts written without spaces, so each character is
/// a token. The kana punctuation `゠` and `・` is not: it separates words.
fn is_unspaced_script(c: char) -> bool {
    matches!(
        c,
        '\u{3040}'..='\u{309f}'
            | '\u{30a1}'..='\u{30fa}'
            | '\u{30fc}'..='\u{30ff}'
            | '\u{31f0}'..='\u{31ff}'
            | '\u{3400}'..='\u{4dbf}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{20000}'..='\u{3134f}'
    )
}

/// `text` cut to at most `max` bytes, at a character boundary.
fn cut(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Releases that cover the same thing, for the picker.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    /// What every release in the group covers.
    pub coverage: Coverage,
    /// Indices into the matches given to [`group_by_coverage`], best
    /// score first; equal scores keep their input order.
    pub items: Vec<usize>,
    /// The best score in the group.
    pub best: f32,
}

/// Groups `matches` by equal [`Coverage`], leaving out dropped ones.
/// Groups come best score first, then by the start of what they cover;
/// equal groups keep the order of their first item.
#[must_use]
pub fn group_by_coverage(matches: &[Match]) -> Vec<Group> {
    let mut index: HashMap<Coverage, usize> = HashMap::new();
    let mut groups: Vec<Group> = Vec::new();
    for (i, m) in matches.iter().enumerate() {
        if m.strength == Strength::Dropped || !m.score.is_finite() {
            continue;
        }
        let at = *index.entry(m.coverage).or_insert_with(|| {
            groups.push(Group {
                coverage: m.coverage,
                items: Vec::new(),
                best: 0.0,
            });
            groups.len() - 1
        });
        let group = &mut groups[at];
        group.items.push(i);
        group.best = group.best.max(m.score);
    }
    for group in &mut groups {
        group
            .items
            .sort_by(|&a, &b| matches[b].score.total_cmp(&matches[a].score));
    }
    let start = |c: &Coverage| {
        c.volumes
            .or(c.chapters)
            .or(c.unmarked)
            .map(|r| (r.start, r.end))
    };
    groups.sort_by(|a, b| {
        b.best
            .total_cmp(&a.best)
            .then_with(|| match (start(&a.coverage), start(&b.coverage)) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
    });
    groups
}

/// The volumes and chapters the library has for a work.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Holdings {
    /// Volume numbers in the library.
    pub volumes: BTreeSet<Number>,
    /// Chapter numbers in the library.
    pub chapters: BTreeSet<Number>,
}

/// What a release's numbers were compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unit {
    /// Volumes: the release has a volume range, or an unmarked one,
    /// which is taken for volumes.
    Volumes,
    /// Chapters: the release has a chapter range and no volume range, or
    /// the library has only chapters (see [`Holdings::compare`]).
    Chapters,
}

/// Whether the library has what a release covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ownership {
    /// The library has none of it.
    New,
    /// The library has some of it.
    PartlyNew,
    /// The library has all of it.
    Owned,
    /// The release names no number, so it cannot be compared.
    Unknown,
}

/// The library compared with one release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    /// New, partly new, owned or unknown.
    pub ownership: Ownership,
    /// What was compared, when anything was.
    pub unit: Option<Unit>,
    /// How many volumes or chapters the release covers: every whole
    /// number in its range, and a fractional first or last number.
    pub total: u64,
    /// The covered numbers the library has, in order.
    pub owned: Vec<Number>,
    /// The covered numbers the library lacks, as ranges in order.
    pub missing: Vec<NumberRange>,
}

impl Holdings {
    /// Compares the library with what `coverage` covers. A volume range
    /// decides when there is one (`v03 c012` is owned when volume 3 is);
    /// else a chapter range; else an unmarked range, taken for volumes.
    /// A library with chapters and no volumes is compared by chapter
    /// whenever the release has a chapter or unmarked range: its volumes
    /// say nothing about what that library holds.
    #[must_use]
    pub fn compare(&self, coverage: &Coverage) -> Comparison {
        let by_chapter = self.volumes.is_empty() && !self.chapters.is_empty();
        let volumes = (Unit::Volumes, &self.volumes);
        let chapters = (Unit::Chapters, &self.chapters);
        let picked = match (coverage.volumes, coverage.chapters, coverage.unmarked) {
            (v, Some(r), _) if v.is_none() || by_chapter => Some((r, chapters)),
            (Some(r), _, _) => Some((r, volumes)),
            (None, None, Some(r)) => Some((r, if by_chapter { chapters } else { volumes })),
            _ => None,
        };
        let Some((range, (unit, have))) = picked else {
            return Comparison {
                ownership: Ownership::Unknown,
                unit: None,
                total: 0,
                owned: Vec::new(),
                missing: Vec::new(),
            };
        };
        let mut comparison = compare_range(range, have);
        comparison.unit = Some(unit);
        comparison
    }
}

fn compare_range(range: NumberRange, have: &BTreeSet<Number>) -> Comparison {
    let (start, end) = (range.start, range.end);
    let mut total = 0u64;
    let mut wholes = 0u64;
    let mut owned = Vec::new();
    let mut missing = Vec::new();
    if start <= end {
        let mut single = |n: Number, owned: &mut Vec<Number>, missing: &mut Vec<NumberRange>| {
            total += 1;
            if have.contains(&n) {
                owned.push(n);
            } else {
                missing.push(NumberRange::single(n));
            }
        };
        if start.thousandths != 0 {
            single(start, &mut owned, &mut missing);
        }
        let first = u64::from(start.whole) + u64::from(start.thousandths != 0);
        let last = u64::from(end.whole);
        if first <= last {
            wholes = last - first + 1;
            let mut next = first;
            let lo = Number::whole(u32::try_from(first).unwrap_or(u32::MAX));
            for &n in have.range(lo..=Number::whole(end.whole)) {
                if n.thousandths != 0 {
                    continue;
                }
                let at = u64::from(n.whole);
                if at > next {
                    missing.push(whole_range(next, at - 1));
                }
                owned.push(n);
                next = at + 1;
            }
            if next <= last {
                missing.push(whole_range(next, last));
            }
        }
        if end.thousandths != 0 && end != start {
            single(end, &mut owned, &mut missing);
        }
    }
    let total = total + wholes;
    let ownership = if total == 0 {
        Ownership::Unknown
    } else if owned.is_empty() {
        Ownership::New
    } else if owned.len() as u64 == total {
        Ownership::Owned
    } else {
        Ownership::PartlyNew
    };
    Comparison {
        ownership,
        unit: None,
        total,
        owned,
        missing,
    }
}

/// The whole numbers `from..=to`; both fit a `u32`, since they come from
/// a range of `u32` numbers.
fn whole_range(from: u64, to: u64) -> NumberRange {
    let n = |v: u64| Number::whole(u32::try_from(v).unwrap_or(u32::MAX));
    NumberRange {
        start: n(from),
        end: n(to),
    }
}

impl From<domain::library::Number> for Number {
    fn from(n: domain::library::Number) -> Self {
        let t = n.thousandths();
        Self {
            whole: t / 1000,
            // Below 1000, so it fits.
            thousandths: u16::try_from(t % 1000).unwrap_or(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<String> {
        tokens(s)
    }

    #[test]
    fn tokens_fold_scripts_and_marks() {
        assert_eq!(toks("Ｅｘａｍｐｌｅ"), ["example"]);
        assert_eq!(toks("STRASSE straße"), ["strasse", "strasse"]);
        assert_eq!(toks("STRAẞE"), ["strasse"]);
        assert_eq!(toks("ΛΟΓΟΣ λογος λογοσ"), ["λογοσ", "λογοσ", "λογοσ"]);
        // Marks around a dropped apostrophe come out in canonical order.
        assert_eq!(toks("a\u{1e01b}'\u{c55}"), toks("a\u{c55}\u{1e01b}"));
        assert_eq!(toks("İsim"), ["isim"]);
        assert_eq!(toks("サンプル漫画"), ["サ", "ン", "プ", "ル", "漫", "画"]);
        assert_eq!(toks("ｻﾝﾌﾟﾙ"), ["サ", "ン", "プ", "ル"]);
        assert_eq!(toks("Example\u{200b}Manga"), ["examplemanga"]);
        assert_eq!(toks("Example & Sample"), ["example", "and", "sample"]);
        assert_eq!(
            toks("Part 007, 1st, 12th, 2ndary"),
            ["part", "7", "1", "12", "2ndary"]
        );
        assert_eq!(toks("I V X II IX"), ["i", "v", "x", "2", "9"]);
        assert_eq!(toks("VI vii Mix Vie"), ["6", "7", "mix", "vie"]);
        assert_eq!(toks("12345th 1234th"), ["12345th", "1234"]);
        // A mark with no word before it is dropped, not a token.
        assert_eq!(toks("\u{e48}"), Vec::<String>::new());
        assert_eq!(toks("\u{e48}ไม\u{e48}"), ["ไม\u{e48}"]);
        assert_eq!(toks("サ゠ン・プ"), ["サ", "ン", "プ"]);
        assert_eq!(toks("0 00"), ["0", "0"]);
    }

    #[test]
    fn subtitle_heads() {
        assert_eq!(subtitle_head("Example: The Sequel"), Some("Example"));
        assert_eq!(subtitle_head("Example - Sequel ~ More"), Some("Example"));
        assert_eq!(subtitle_head("Example:"), None);
        assert_eq!(subtitle_head(": Example"), None);
        assert_eq!(subtitle_head("Example-Manga"), None);
    }

    #[test]
    fn jaccard_counts_repeats() {
        let a = toks("a a b");
        let b = toks("a b");
        assert!((jaccard(&a, &b) - 2.0 / 3.0).abs() < 1e-6);
        assert!((jaccard(&a, &a) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn domain_numbers_convert() {
        let n: Number = domain::library::Number::from_thousandths(12_500).into();
        assert_eq!((n.whole, n.thousandths), (12, 500));
    }
}
