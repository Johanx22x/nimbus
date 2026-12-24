// SPDX-FileCopyrightText: 2026 The Nimbus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Title scoring for anime releases (M3 plan, scope 4; ADR 0021, 0023).
//!
//! [`Work::score_anime`] scores a parsed [`AnimeRelease`] title against
//! an anime work's titles with the rules of [`super`], and on top of them
//! sets aside the words that name an entry of a show rather than the show:
//!
//! - **Season, part and cour words** at the end of a title: `2nd
//!   Season`, `Second Season`, `Season 2`, `S2`, `第2期`, `Part 2`,
//!   `Cour 2`, `2nd Cour`, and a number from 2 to 9 (`II` to `IX` read as
//!   numbers) that ends a title of at least two other words (`Example
//!   Anime II`);
//! - **years** (`2019`, `(2019)`) at the end of a title;
//! - **kind markers**: `TV`, `ONA`, `Movie`, `Film`, `The Movie`,
//!   `Gekijouban` (also first), `劇場版` (first), `OVA`, `OAV`, `OAD`,
//!   `Special`, `SP`, at the end of a title.
//!
//! What is set aside is kept as [`TitleHints`]: the release's (with the
//! season, part and kind the parser read from the rest of its name) and
//! the matched work title's. A title whose base, once those words are set
//! aside, would be one word of fewer than four characters keeps them, so
//! a short title does not meet every title that starts with it.
//!
//! On top of the manga scores, the best of:
//!
//! - `0.95` when the bases are equal, a leading `the` aside
//!   ([`TitleMatchKind::WithoutMarkers`]): `Example Anime` against
//!   `Example Anime 2nd Season`, the same show; which season a release
//!   is comes from its numbers and the season chain, not from the title;
//! - `0.9` when the bases are equal once spelled the same way
//!   ([`TitleMatchKind::Romanised`]): long vowels (`ou`, `oo`, `oh`
//!   before a consonant or at the end, `uu`, `aa`, `ii`, `ee` read as one
//!   vowel, as macrons already are), the particle `wo` as `o`, and words
//!   joined or split (`Shinsekai` and `Shin-Sekai`), when both bases,
//!   joined, have four characters or more; a respelled base that only
//!   partly matches scores as in [`super`], at most `0.9`;
//! - `0.85` when one base equals the other title's base before its
//!   subtitle and both name the same season (`Example Anime S2` against
//!   `Example Anime 2nd Season: The Second Arc`,
//!   [`TitleMatchKind::BeforeSubtitle`]); else `0.75`, as in [`super`].
//!
//! Then a cap: when the two sides name another entry, the score is at
//! most `0.75`, a weak match ([`TitleMatchKind::OtherEntry`]). They do
//! when both give a season and the seasons do not overlap, both give a
//! part or a year and they differ, or their kinds differ: a film, an OVA
//! or a special against a series (a `TV` or `ONA` marker, or none) or
//! against each other.
//!
//! Scores stay symmetric for release and work titles alone: the release's
//! parsed season, part and kind are what can make them differ. Cost is
//! linear in the title, cut to [`MAX_INPUT`] bytes like the manga path.

use domain::library::MediaKind;

use super::{
    BEFORE_SUBTITLE, Prepared, Strength, TitleMatch, TitleMatchKind, WITHOUT_ARTICLE, Work,
    compare_tokens, cut, head_tokens, tokens, without_article,
};
use crate::anime::{AnimeRelease, Kind};
use crate::release::MAX_INPUT;

/// Score of equal bases, once season, year and kind words are set aside.
const WITHOUT_MARKERS: f32 = WITHOUT_ARTICLE;

/// Score of equal bases spelled differently.
const ROMANISED: f32 = 0.9;

/// Score of a base equal to the other title before its subtitle, both
/// naming the same season.
const SEASON_BEFORE_SUBTITLE: f32 = 0.85;

/// Cap of two titles that name different entries.
const OTHER_ENTRY: f32 = BEFORE_SUBTITLE;

/// Fewest characters of a one-word base, and of a joined base.
const MIN_SHORT: usize = 4;

/// Where a season hint comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HintSource {
    /// The parser read it from the release name outside its title (`S2`,
    /// `Season 2`): it is already [`AnimeRelease::season`].
    Name,
    /// Words in a title (`Example Anime II`, `Example Anime 2nd Season`),
    /// which the parser left in it.
    Title,
}

/// A season or season range a title or name implies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SeasonHint {
    /// The first season.
    pub start: u32,
    /// The last season; equal to `start` for one season.
    pub end: u32,
    /// Where it was read.
    pub source: HintSource,
}

impl SeasonHint {
    fn title(season: u32) -> Self {
        Self {
            start: season,
            end: season,
            source: HintSource::Title,
        }
    }

    fn overlaps(self, other: Self) -> bool {
        self.start <= other.end && other.start <= self.end
    }
}

/// A kind marker in a title.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Marker {
    /// `TV`.
    Tv,
    /// `ONA`.
    Ona,
    /// `Movie`, `Film`, `Gekijouban`, `劇場版`.
    Movie,
    /// `OVA`, `OAV`, `OAD`.
    Ova,
    /// `Special`, `SP`.
    Special,
}

impl Marker {
    /// The parser's kind as a marker; the kinds that belong to a series
    /// entry (recaps, creditless openings and endings, previews) give
    /// none.
    fn of(kind: Kind) -> Option<Self> {
        match kind {
            Kind::Special => Some(Self::Special),
            Kind::Ova | Kind::Oad => Some(Self::Ova),
            Kind::Ona => Some(Self::Ona),
            Kind::Movie => Some(Self::Movie),
            Kind::Regular
            | Kind::Recap
            | Kind::CreditlessOpening
            | Kind::CreditlessEnding
            | Kind::Preview => None,
        }
    }
}

/// The kind of entry a marker names: a series (no marker, `TV`, `ONA`)
/// or the marker itself.
fn entry_class(marker: Option<Marker>) -> Option<Marker> {
    match marker {
        None | Some(Marker::Tv | Marker::Ona) => None,
        other => other,
    }
}

/// What a title or name says beyond the show's name: the words set aside
/// before comparing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TitleHints {
    /// The season or season range.
    pub season: Option<SeasonHint>,
    /// The part or cour.
    pub part: Option<u32>,
    /// A year.
    pub year: Option<u16>,
    /// A kind marker.
    pub marker: Option<Marker>,
}

impl TitleHints {
    /// `self`, with the fields it lacks taken from `other`.
    fn or(self, other: Self) -> Self {
        Self {
            season: self.season.or(other.season),
            part: self.part.or(other.part),
            year: self.year.or(other.year),
            marker: self.marker.or(other.marker),
        }
    }

    /// Whether `self` and `other` name different entries.
    fn disagree(&self, other: &Self) -> bool {
        let differ =
            |a: Option<u32>, b: Option<u32>| matches!((a, b), (Some(a), Some(b)) if a != b);
        matches!((self.season, other.season), (Some(a), Some(b)) if !a.overlaps(b))
            || differ(self.part, other.part)
            || differ(self.year.map(u32::from), other.year.map(u32::from))
            || entry_class(self.marker) != entry_class(other.marker)
    }

    /// Whether both name a season, and the same one.
    fn same_season(&self, other: &Self) -> bool {
        matches!((self.season, other.season), (Some(a), Some(b)) if a.overlaps(b))
    }
}

/// An anime release scored against a work, with the reasons.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimeMatch {
    /// The score, in `[0, 1]`, on the same scale as [`super::Match`].
    pub score: f32,
    /// How the score is shown.
    pub strength: Strength,
    /// How the title matched.
    pub title: TitleMatch,
    /// What the release says beyond its show's name: its title's season,
    /// part, year and kind words, and the season, part and kind its
    /// parser read from the rest of the name, which come first.
    pub release: TitleHints,
    /// What the work title that scored best says beyond the show's name;
    /// empty when none scored.
    pub work: TitleHints,
}

impl AnimeMatch {
    /// The season the release implies, for the episode matcher: the
    /// parser's ([`HintSource::Name`]), else its title's words
    /// ([`HintSource::Title`]), which the parser leaves in the title
    /// (`Example Anime II - 03` has no parsed season).
    #[must_use]
    pub fn season_hint(&self) -> Option<SeasonHint> {
        self.release.season
    }
}

/// The anime forms of one title.
#[derive(Debug, Clone)]
pub(super) struct Form {
    hints: TitleHints,
    /// The tokens without the words set aside.
    base: Vec<String>,
    /// The tokens before the subtitle without the words set aside, when
    /// the title has a subtitle.
    head_base: Option<Vec<String>>,
    /// `base`, respelled ([`romanise`]).
    romanised: Vec<String>,
    /// `romanised` without spaces.
    joined: String,
    /// Whether words were set aside: `base` is not the whole title.
    stripped: bool,
    /// Whether respelling changed a word: `romanised` is not `base`.
    respelled: bool,
}

impl Form {
    /// The forms of a title whose tokens are `words` and whose tokens
    /// before its subtitle are `head`.
    pub(super) fn new(words: &[String], head: Option<&[String]>) -> Self {
        let (base, hints) = strip(words);
        let (head_base, head_hints) = match head.map(strip) {
            Some((b, h)) => (Some(b), h),
            None => (None, TitleHints::default()),
        };
        let romanised: Vec<String> = base.iter().map(|t| respell(t)).collect();
        let joined = romanised.concat();
        Self {
            hints: hints.or(head_hints),
            stripped: base.len() != words.len(),
            respelled: romanised != base,
            base,
            head_base,
            romanised,
            joined,
        }
    }
}

impl Work {
    /// Scores the title of the anime `release` against the work's titles
    /// and keeps the best; see the module docs of [`super`] for the
    /// shared rules and of this module for the anime ones. A manga work
    /// scores every anime release 0 ([`TitleMatchKind::UnsupportedKind`]).
    #[must_use]
    pub fn score_anime(&self, release: &AnimeRelease) -> AnimeMatch {
        let none = |kind| TitleMatch { kind, source: None };
        let parsed = TitleHints {
            season: release.season.map(|s| SeasonHint {
                start: s.start,
                end: s.end,
                source: HintSource::Name,
            }),
            part: release.part,
            year: None,
            marker: Marker::of(release.kind),
        };
        let title = release
            .title
            .as_deref()
            .map_or_default(|r| cut(r, MAX_INPUT));
        let words = tokens(title);
        let head = head_tokens(title, &words);
        let mut form = Form::new(&words, head.as_deref());
        form.hints = parsed.or(form.hints);
        let result = |score: f32, title, work| AnimeMatch {
            score,
            strength: Strength::of(score),
            title,
            release: form.hints,
            work,
        };
        if self.kind != MediaKind::Anime {
            return result(
                0.0,
                none(TitleMatchKind::UnsupportedKind),
                TitleHints::default(),
            );
        }
        if words.is_empty() || self.titles.is_empty() {
            return result(0.0, none(TitleMatchKind::NoTitle), TitleHints::default());
        }
        let mut best = (0.0, none(TitleMatchKind::Unrelated), TitleHints::default());
        for prepared in &self.titles {
            let Some(work) = &prepared.anime else {
                continue;
            };
            let (score, kind) = compare_anime(&words, head.as_deref(), &form, prepared, work);
            // Strictly greater: on a tie, the earlier title is kept.
            if score > best.0 {
                let matched = TitleMatch {
                    kind,
                    source: Some(prepared.source),
                };
                best = (score, matched, work.hints);
            }
        }
        result(best.0, best.1, best.2)
    }
}

/// The anime score of a release (its tokens, head and forms) against one
/// work title.
fn compare_anime(
    words: &[String],
    head: Option<&[String]>,
    release: &Form,
    title: &Prepared,
    work: &Form,
) -> (f32, TitleMatchKind) {
    let (mut score, mut kind) = compare_tokens(words, head, &title.tokens, title.head.as_deref());
    let mut consider = |s: f32, k: TitleMatchKind| {
        if s > score {
            (score, kind) = (s, k);
        }
    };

    // Each comparison below is skipped when its forms are the ones
    // already compared: it could only score the same or less.
    if release.stripped || work.stripped {
        let (s, k) = compare_tokens(&release.base, None, &work.base, None);
        let k = match k {
            TitleMatchKind::Exact | TitleMatchKind::WithoutArticle => {
                TitleMatchKind::WithoutMarkers
            }
            k => k,
        };
        consider(s.min(WITHOUT_MARKERS), k);
    }

    // Respelling makes short words meet too easily (`kou` and `ko`):
    // only bases of four characters or more are respelled.
    let long = |f: &Form| f.joined.chars().count() >= MIN_SHORT;
    if long(release) && long(work) {
        if release.joined == work.joined {
            consider(ROMANISED, TitleMatchKind::Romanised);
        } else if release.respelled || work.respelled {
            let (s, k) = compare_tokens(&release.romanised, None, &work.romanised, None);
            if matches!(k, TitleMatchKind::Exact | TitleMatchKind::WithoutArticle) {
                consider(ROMANISED, TitleMatchKind::Romanised);
            } else {
                consider(s.min(ROMANISED), k);
            }
        }
    }

    let same = |a: Option<&Vec<String>>, b: &[String]| {
        a.is_some_and(|a| without_article(a) == without_article(b))
    };
    if same(work.head_base.as_ref(), &release.base) || same(release.head_base.as_ref(), &work.base)
    {
        let s = if release.hints.same_season(&work.hints) {
            SEASON_BEFORE_SUBTITLE
        } else {
            BEFORE_SUBTITLE
        };
        consider(s, TitleMatchKind::BeforeSubtitle);
    }

    if release.hints.disagree(&work.hints) && score > OTHER_ENTRY {
        (score, kind) = (OTHER_ENTRY, TitleMatchKind::OtherEntry);
    }
    (score.clamp(0.0, 1.0), kind)
}

/// `title` respelled the way anime titles are compared besides their
/// plain form: [`super::normalise`], then long vowels and `wo` folded in
/// each word of ASCII letters (see the module docs). A fixed point:
/// respelling it again gives it back.
///
/// ```
/// use parser::matching::romanise;
/// assert_eq!(romanise("Kyouko wo Sagase"), romanise("Kyōko o Sagase"));
/// assert_eq!(romanise("Ohno Kuuki"), "ono kuki");
/// ```
#[must_use]
pub fn romanise(title: &str) -> String {
    tokens(cut(title, MAX_INPUT))
        .iter()
        .map(|t| respell(t))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `title`'s base, normalised, and the hints set aside from it: the
/// words of its end, then of its part before a subtitle, that name a
/// season, part, year or kind (see the module docs).
///
/// ```
/// use parser::matching::{title_hints, Marker};
/// let (base, hints) = title_hints("Example Anime 2nd Season Part 2 (TV)");
/// assert_eq!(base, "example anime");
/// assert_eq!(hints.season.map(|s| s.start), Some(2));
/// assert_eq!(hints.part, Some(2));
/// assert_eq!(hints.marker, Some(Marker::Tv));
/// ```
#[must_use]
pub fn title_hints(title: &str) -> (String, TitleHints) {
    let title = cut(title, MAX_INPUT);
    let words = tokens(title);
    let head = head_tokens(title, &words);
    let form = Form::new(&words, head.as_deref());
    (form.base.join(" "), form.hints)
}

/// One normalised word respelled: long vowels as one vowel, `oh` before
/// a consonant or at the end as `o`, and the word `wo` as `o`. Words
/// with a character outside ASCII are kept; digits are never folded.
fn respell(word: &str) -> String {
    if !word.is_ascii() {
        return word.to_owned();
    }
    let bytes = word.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    for (i, &b) in bytes.iter().enumerate() {
        let long = match (out.last(), b) {
            (Some(b'o'), b'u' | b'o')
            | (Some(b'u'), b'u')
            | (Some(b'a'), b'a')
            | (Some(b'i'), b'i')
            | (Some(b'e'), b'e') => true,
            (Some(b'o'), b'h') => bytes.get(i + 1).is_none_or(|n| !is_vowel(*n)),
            _ => false,
        };
        if !long {
            out.push(b);
        }
    }
    let out = String::from_utf8(out).unwrap_or_default();
    // Folding can leave a roman numeral (`iiv` is `iv`): read it as the
    // normaliser would, so respelling again changes nothing.
    let out = super::canonical(out);
    // `wo` is checked after folding, as `wou` folds to it.
    if out == "wo" { "o".to_owned() } else { out }
}

fn is_vowel(b: u8) -> bool {
    matches!(b, b'a' | b'e' | b'i' | b'o' | b'u')
}

/// A season, part or cour number: one to three digits, from 1.
fn small(word: &str) -> Option<u32> {
    if word.is_empty() || word.len() > 3 || !word.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    word.parse().ok().filter(|&n| n >= 1)
}

/// `second` to `tenth`, and `first`.
fn ordinal(word: &str) -> Option<u32> {
    const WORDS: [&str; 10] = [
        "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
        "tenth",
    ];
    let at = WORDS.iter().position(|w| *w == word)?;
    u32::try_from(at + 1).ok()
}

/// `s2`, `s02`.
fn season_token(word: &str) -> Option<u32> {
    word.strip_prefix('s').and_then(|n| {
        let n = n.trim_start_matches('0');
        small(n)
    })
}

/// A year from 1900 to 2099.
fn year(word: &str) -> Option<u16> {
    if word.len() != 4 {
        return None;
    }
    word.parse::<u16>()
        .ok()
        .filter(|y| (1900..=2099).contains(y))
}

/// A kind marker word.
fn marker(word: &str) -> Option<Marker> {
    Some(match word {
        "tv" => Marker::Tv,
        "ona" => Marker::Ona,
        "movie" | "film" | "gekijouban" | "gekijoban" => Marker::Movie,
        "ova" | "oav" | "oad" => Marker::Ova,
        "special" | "specials" | "sp" => Marker::Special,
        _ => return None,
    })
}

/// What one step at the end of a title sets aside.
enum Step {
    Season(u32),
    Part(u32),
    Year(u16),
    Marker(Marker),
}

/// The words that end `t` and name a season, part, year or kind, as a
/// step and how many words it takes. `bare` allows a bare number.
fn step_at_end(t: &[String], bare: bool) -> Option<(Step, usize)> {
    let last = t.last()?.as_str();
    let before = t.len().checked_sub(2).map(|i| t[i].as_str());
    let before2 = t.len().checked_sub(3).map(|i| t[i].as_str());
    if last == "season"
        && let Some(n) = before.and_then(|w| small(w).or_else(|| ordinal(w)))
    {
        return Some((Step::Season(n), 2));
    }
    if matches!(last, "cour" | "part")
        && let Some(n) = before.and_then(|w| small(w).or_else(|| ordinal(w)))
    {
        return Some((Step::Part(n), 2));
    }
    if let Some(n) = small(last) {
        match before {
            Some("season") => return Some((Step::Season(n), 2)),
            Some("part" | "cour") => return Some((Step::Part(n), 2)),
            _ => {}
        }
    }
    if last == "期"
        && let Some(n) = before.and_then(small)
    {
        let used = if before2 == Some("第") { 3 } else { 2 };
        return Some((Step::Season(n), used));
    }
    if let Some(n) = season_token(last) {
        return Some((Step::Season(n), 1));
    }
    if let Some(y) = year(last) {
        return Some((Step::Year(y), 1));
    }
    if let Some(m) = marker(last) {
        let used = if last == "movie" && before == Some("the") {
            2
        } else {
            1
        };
        return Some((Step::Marker(m), used));
    }
    if bare && let Some(n) = small(last).filter(|n| (2..=9).contains(n)) {
        return Some((Step::Season(n), 1));
    }
    None
}

/// `words` without the words that name a season, part, year or kind,
/// and what they say. Each hint is taken once, from the end; a base that
/// would be too short to compare keeps every word and gives no hints.
fn strip(words: &[String]) -> (Vec<String>, TitleHints) {
    let mut hints = TitleHints::default();
    let mut start = 0;
    let mut end = words.len();
    // A title of nothing else keeps it: its base is empty, so unusable.
    if words
        .first()
        .is_some_and(|w| matches!(w.as_str(), "gekijouban" | "gekijoban"))
    {
        hints.marker = Some(Marker::Movie);
        start = 1;
    } else if words.get(..3).is_some_and(|w| w == ["劇", "場", "版"]) {
        hints.marker = Some(Marker::Movie);
        start = 3;
    }
    loop {
        let t = &words[start..end];
        // A bare number is a season only after two other words.
        let bare = hints.season.is_none() && t.len() >= 3;
        let Some((step, used)) = step_at_end(t, bare) else {
            break;
        };
        if used >= t.len() {
            break;
        }
        // Each hint once: a second of a kind ends the stripping.
        let free = match step {
            Step::Season(_) => hints.season.is_none(),
            Step::Part(_) => hints.part.is_none(),
            Step::Year(_) => hints.year.is_none(),
            Step::Marker(_) => hints.marker.is_none(),
        };
        if !free {
            break;
        }
        match step {
            Step::Season(n) => hints.season = Some(SeasonHint::title(n)),
            Step::Part(n) => hints.part = Some(n),
            Step::Year(y) => hints.year = Some(y),
            Step::Marker(m) => hints.marker = Some(m),
        }
        end -= used;
    }
    let base = &words[start..end];
    let usable = base.len() >= 2 || base.first().is_some_and(|w| w.chars().count() >= MIN_SHORT);
    // A base that is the whole title has no hints: the same either way.
    if usable {
        (base.to_vec(), hints)
    } else {
        (words.to_vec(), TitleHints::default())
    }
}
